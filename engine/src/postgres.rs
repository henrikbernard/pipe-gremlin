//! Postgres: how to get in, what's in there, and databases of Gremlin's own.
//!
//! This knows nothing about dbt or gremlin.yml.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fmt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use postgres::{
    Client, Config, GenericClient, NoTls, Transaction,
    config::SslMode,
    error::SqlState,
    types::{FromSql, Type},
};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::{
    floor::Halt,
    jinja::{quote_ident, quote_text},
    warehouse::{Column, Rows, lock},
};

/// The oldest version that Gremlin was tried with.
const OLDEST: i32 = 150_000;
/// Looking at data must never tie up a database for long.
const LOOK_LIMIT: Duration = Duration::from_secs(15);
/// Cells are cut to this many characters before they leave the database.
const CELL_LIMIT: usize = 400;
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
/// How Gremlin's own connections are called, so that they can be told apart from those of a step.
const OWN_NAME: &str = "gremlin";
/// In the description of every database that Gremlin made.
const MARK: &str = "Made by Pipe Gremlin, which can throw it away at any moment.";
/// From this many rows, the number of different values is what Postgres itself estimates.
const LARGE: f64 = 200_000.0;

/// What went wrong, in the words of Postgres.
#[derive(Debug)]
pub struct Refusal {
    text: String,
    code: Option<SqlState>,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Refusal {}

impl From<postgres::Error> for Refusal {
    fn from(error: postgres::Error) -> Self {
        let Some(db) = error.as_db_error() else {
            // The part that says what's really wrong is the last one.
            let mut cause: &dyn std::error::Error = &error;
            while let Some(next) = cause.source() {
                cause = next;
            }
            return Self { text: cause.to_string(), code: None };
        };
        let more = [db.detail(), db.hint()];
        let lines = [db.message()].into_iter().chain(more.into_iter().flatten());
        Self { text: lines.collect::<Vec<_>>().join("\n"), code: Some(db.code().clone()) }
    }
}

/// Whether it went wrong because of this.
pub fn is(error: &anyhow::Error, code: &SqlState) -> bool {
    error.downcast_ref::<Refusal>().is_some_and(|refusal| refusal.code.as_ref() == Some(code))
}

/// Whether Postgres itself said no, and not because someone asked it to stop.
pub fn is_refusal(error: &anyhow::Error) -> bool {
    error.is::<Refusal>() && !is(error, &SqlState::QUERY_CANCELED)
}

/// Whether it went wrong because a table or schema isn't there.
pub fn is_missing(error: &anyhow::Error) -> bool {
    is(error, &SqlState::UNDEFINED_TABLE) || is(error, &SqlState::INVALID_SCHEMA_NAME)
}

fn refused(error: postgres::Error) -> anyhow::Error {
    Refusal::from(error).into()
}

/// How a connection was written down.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Style {
    /// postgresql://…, or the way SQLAlchemy writes it, with a driver behind a plus.
    Link,
    /// host=… dbname=…
    Words,
}

/// Where a Postgres is, and how to get in. It holds a password, so it's never shown or saved.
#[derive(Clone)]
pub struct Address {
    written: String,
    style: Style,
    settings: BTreeMap<String, String>,
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Address({})", self.place())
    }
}

/// What the driver takes. The rest is for other programs, or about encryption, which is done here.
const KNOWN: [&str; 13] = [
    "user",
    "password",
    "dbname",
    "options",
    "host",
    "hostaddr",
    "port",
    "connect_timeout",
    "keepalives",
    "keepalives_idle",
    "keepalives_interval",
    "keepalives_retries",
    "target_session_attrs",
];

impl Address {
    /// Reads a connection the way Postgres' own programs do. What's wrong is said without repeating it,
    /// because there can be a password in there.
    pub fn parse(written: &str) -> Result<Self> {
        let written = written.trim();
        let (style, settings) = match written.split_once("://") {
            Some((scheme, rest)) if !scheme.contains([' ', '=']) => {
                let kind = scheme.split('+').next().unwrap_or_default().to_lowercase();
                if !matches!(kind.as_str(), "postgres" | "postgresql") {
                    bail!("it starts with '{scheme}://' instead of 'postgresql://'");
                }
                (Style::Link, link(rest)?)
            }
            _ => (Style::Words, words(written)?),
        };
        if settings.contains_key("sslcert") || settings.contains_key("sslkey") {
            bail!("it needs a client certificate (sslcert), and Gremlin can't use those yet");
        }
        if settings.contains_key("service") {
            bail!("it's the name of a service in another file, and Gremlin can't read that. Write out where it leads");
        }
        Ok(Self { written: written.into(), style, settings })
    }

    /// For code that reads the host, the name and the rest one by one.
    pub fn setting(&self, name: &str) -> Option<&str> {
        self.settings.get(name).map(String::as_str)
    }

    pub fn port(&self) -> &str {
        self.setting("port").unwrap_or("5432")
    }

    /// The host, or the folder with the socket.
    pub fn host(&self) -> String {
        if let Some(host) = self.setting("host").or(self.setting("hostaddr")).filter(|host| !host.is_empty()) {
            return host.into();
        }
        // As Postgres' own programs do: a socket on this computer when there is one.
        let socket = format!(".s.PGSQL.{}", self.port());
        let folder = ["/run/postgresql", "/var/run/postgresql", "/tmp"].into_iter().find(|folder| Path::new(folder).join(&socket).exists());
        folder.unwrap_or("localhost").into()
    }

    pub fn is_same(&self, other: &Self) -> bool {
        self.written == other.written
    }

    /// Where it is, to show to people.
    pub fn place(&self) -> String {
        format!("{}:{}", self.host(), self.port())
    }

    /// The same connection to another database, written in the same way.
    pub fn with_database(&self, name: &str) -> String {
        let quoted = format!("'{}'", name.replace('\\', "\\\\").replace('\'', "\\'"));
        if self.style == Style::Words {
            // The last one counts.
            return format!("{} dbname={quoted}", self.written).trim_start().into();
        }
        let (scheme, rest) = self.written.split_once("://").unwrap_or(("postgresql", ""));
        let (main, query) = rest.split_once('?').map_or((rest, None), |(main, query)| (main, Some(query)));
        let who = main.split('/').next().unwrap_or_default();
        let query: Vec<&str> = query.into_iter().flat_map(|q| q.split('&')).filter(|part| !names_database(part)).collect();
        let query = if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) };
        format!("{scheme}://{who}/{}{query}", encode(name))
    }

    /// The same, but in the way that another connection was written. Code can depend on that, such as on the
    /// driver behind the plus.
    pub fn with_database_like(&self, name: &str, other: Option<&str>) -> String {
        let ours = self.with_database(name);
        // Other systems have lists as well, with other words in them.
        let other = other
            .and_then(|other| Self::parse(other).ok())
            .filter(|other| other.style == Style::Link || other.settings.contains_key("host") || other.settings.contains_key("dbname"));
        let Some(other) = other else { return ours };
        match (&self.style, &other.style) {
            (Style::Words, Style::Words) => ours,
            (Style::Link, Style::Link) => {
                let scheme = other.written.split("://").next().unwrap_or("postgresql");
                format!("{scheme}://{}", ours.split_once("://").map_or("", |(_, rest)| rest))
            }
            (_, style) => {
                let mut all = self.settings.clone();
                all.insert("host".into(), self.host());
                all.insert("dbname".into(), name.into());
                all.retain(|_, value| !value.is_empty());
                if *style == Style::Words {
                    let quoted = |value: &str| value.replace('\\', "\\\\").replace('\'', "\\'");
                    return all.iter().map(|(key, value)| format!("{key}='{}'", quoted(value))).collect::<Vec<_>>().join(" ");
                }
                let scheme = other.written.split("://").next().unwrap_or("postgresql");
                all.remove("dbname");
                let query: Vec<String> = all.iter().map(|(key, value)| format!("{}={}", encode(key), encode(value))).collect();
                format!("{scheme}:///{}?{}", encode(name), query.join("&"))
            }
        }
    }

    pub fn password(&self) -> Option<&str> {
        self.setting("password").filter(|password| !password.is_empty())
    }

    /// Lets Gremlin in, or says what's wrong.
    pub fn connect(&self, database: Option<&str>) -> Result<Client> {
        let mut settings = self.settings.clone();
        settings.insert("host".into(), self.host());
        if let Some(name) = database {
            settings.insert("dbname".into(), name.into());
        }
        let known = settings.iter().filter(|(key, value)| KNOWN.contains(&key.as_str()) && !value.is_empty());
        let text = known.map(|(key, value)| format!("{key}='{}'", value.replace('\\', "\\\\").replace('\'', "\\'")));
        // Its own message could repeat the password.
        let mut config = Config::from_str(&text.collect::<Vec<_>>().join(" ")).map_err(|_| anyhow!("Something in it isn't valid."))?;
        config.application_name(OWN_NAME);
        if config.get_connect_timeout().is_none() {
            config.connect_timeout(CONNECT_LIMIT);
        }
        let safety = Safety::of(&self.settings)?;
        config.ssl_mode(safety.mode());
        let client = match safety {
            Safety::Off => config.connect(NoTls),
            _ => config.connect(safety.connector(self.setting("sslrootcert"))?),
        };
        client.map_err(|error| {
            let refusal = Refusal::from(error);
            let hint = if refusal.text == "password missing" { ". Gremlin only takes it from the setting itself" } else { "" };
            anyhow!("{}{hint}", refusal.text)
        })
    }
}

/// Whether this part of a link says which database it is. Its name can be written with a % as well.
fn names_database(part: &str) -> bool {
    decode(part.split('=').next().unwrap_or_default()).is_ok_and(|key| key == "dbname")
}

/// What a link starts with, such as postgresql+psycopg2. None if there's more in front of the ://, because
/// then that's in a password or so.
pub fn scheme(text: &str) -> Option<&str> {
    let (scheme, _) = text.trim().split_once("://")?;
    (!scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+:.-_".contains(c))).then_some(scheme)
}

/// Whether this looks like the way to a Postgres, also when Gremlin itself couldn't use it.
pub fn is_address(value: &str) -> bool {
    let small = value.trim().to_lowercase();
    if ["postgres", "postgresql"]
        .iter()
        .any(|kind| small.contains(&format!("{kind}://")) || small.split(&format!("{kind}+")).skip(1).any(|rest| rest.contains("://")))
    {
        return true;
    }
    // host=… dbname=…, or the same with semicolons.
    let words = words(&small).map(|all| all.into_keys().collect::<Vec<_>>()).unwrap_or_default();
    let parts = small.split(';').filter_map(|part| Some(part.split_once('=')?.0.trim().to_string()));
    let keys: BTreeSet<String> = words.into_iter().chain(parts).collect();
    let any = |names: &[&str]| names.iter().any(|name| keys.contains(*name));
    any(&["dbname", "hostaddr", "service"])
        || (any(&["host"]) && any(&["user", "username", "user id", "database", "password"]))
        || (any(&["driver"]) && small.contains("postgres"))
}

/// How careful a connection is, with the names that Postgres' own programs use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Safety {
    /// disable
    Off,
    /// allow and prefer: encrypted when the server can.
    IfPossible,
    /// require: encrypted, by whoever answers.
    Encrypted,
    /// verify-ca: by a server with a certificate from someone we trust.
    Trusted,
    /// verify-full: and it's the server we asked for.
    Verified,
}

impl Safety {
    fn of(settings: &BTreeMap<String, String>) -> Result<Self> {
        let own_root = settings.get("sslrootcert").is_some_and(|path| !path.is_empty());
        let system = settings.get("sslrootcert").is_some_and(|path| path == "system");
        Ok(match settings.get("sslmode").map(String::as_str) {
            // Anyone can get a certificate that a computer trusts, so then the name has to be right too.
            None | Some("" | "verify-full") if system => Self::Verified,
            Some(_) if system => bail!("With sslrootcert=system, the only sslmode is verify-full."),
            Some("disable") => Self::Off,
            None | Some("" | "prefer" | "allow") => Self::IfPossible,
            // As in Postgres' own programs.
            Some("require") if own_root || usual_root().is_some() => Self::Trusted,
            Some("require") => Self::Encrypted,
            Some("verify-ca") => Self::Trusted,
            Some("verify-full") => Self::Verified,
            Some(_) => bail!("Its sslmode isn't one that Postgres knows."),
        })
    }

    fn mode(self) -> SslMode {
        match self {
            Self::Off => SslMode::Disable,
            Self::IfPossible => SslMode::Prefer,
            _ => SslMode::Require,
        }
    }

    fn connector(self, root: Option<&str>) -> Result<MakeRustlsConnect> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone()).with_safe_default_protocol_versions()?;
        if self == Self::Verified {
            return Ok(MakeRustlsConnect::new(builder.with_root_certificates(roots(root)?).with_no_client_auth()));
        }
        let chain = match self {
            Self::Trusted => {
                Some(WebPkiServerVerifier::builder_with_provider(Arc::new(roots(root)?), provider.clone()).build().context("sslrootcert")?)
            }
            _ => None,
        };
        let verifier = Arc::new(AnyName { provider, chain });
        Ok(MakeRustlsConnect::new(builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth()))
    }
}

/// Where Postgres' own programs look for a certificate when nobody names one.
fn usual_root() -> Option<PathBuf> {
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".postgresql/root.crt")).filter(|path| path.exists())
}

/// The certificates to trust: the ones someone named, their own, or else those of this computer.
fn roots(named: Option<&str>) -> Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    let file = named.filter(|name| !name.is_empty() && *name != "system").map(PathBuf::from);
    let file = file.or_else(|| usual_root().filter(|_| named != Some("system")));
    match file {
        Some(path) => {
            let certificates = CertificateDer::pem_file_iter(&path).and_then(|all| all.collect::<Result<Vec<_>, _>>());
            store.add_parsable_certificates(certificates.map_err(|_| anyhow!("Can't read the certificate in {}", path.display()))?);
        }
        None => {
            store.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        }
    }
    if store.is_empty() {
        bail!("There are no certificates to check the server with. Name one with sslrootcert.");
    }
    Ok(store)
}

/// Takes a server with another name than we asked for. Without a chain, takes any server at all. That's
/// what sslmode=require means everywhere: nobody can listen in, but it says nothing about who answers.
#[derive(Debug)]
struct AnyName {
    provider: Arc<CryptoProvider>,
    chain: Option<Arc<WebPkiServerVerifier>>,
}

impl ServerCertVerifier for AnyName {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        between: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let Some(chain) = &self.chain else { return Ok(ServerCertVerified::assertion()) };
        match chain.verify_server_cert(end, between, name, ocsp, now) {
            // Names are only looked at once the rest is fine.
            Err(rustls::Error::InvalidCertificate(CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. })) => {
                Ok(ServerCertVerified::assertion())
            }
            result => result,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// What comes after postgresql://
fn link(rest: &str) -> Result<BTreeMap<String, String>> {
    let mut settings = BTreeMap::new();
    let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (who, database) = main.split_once('/').unwrap_or((main, ""));
    let (login, hosts) = who.rsplit_once('@').map_or((None, who), |(login, hosts)| (Some(login), hosts));
    if let Some(login) = login {
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        settings.insert("user".into(), decode(user)?);
        settings.insert("password".into(), decode(password)?);
    }
    let (mut names, mut ports) = (Vec::new(), Vec::new());
    for host in hosts.split(',').filter(|host| !host.is_empty()) {
        // The colons of an IPv6 address are in brackets.
        let (name, port) = match host.strip_prefix('[').and_then(|host| host.split_once(']')) {
            Some((name, port)) => (name, port.strip_prefix(':')),
            None => host.split_once(':').map_or((host, None), |(name, port)| (name, Some(port))),
        };
        names.push(decode(name)?);
        ports.push(port.filter(|port| !port.is_empty()).unwrap_or("5432").to_string());
    }
    if names.iter().any(|name| !name.is_empty()) {
        settings.insert("host".into(), names.join(","));
    }
    if !ports.is_empty() {
        settings.insert("port".into(), ports.join(","));
    }
    if !database.is_empty() {
        settings.insert("dbname".into(), decode(database)?);
    }
    for part in query.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=').context("something after the ? has no value")?;
        settings.insert(decode(key)?, decode(value)?);
    }
    // JDBC's name for it.
    if settings.get("ssl").is_some_and(|value| value == "true") {
        settings.entry("sslmode".into()).or_insert_with(|| "require".into());
    }
    Ok(settings)
}

/// host=… dbname='…'
fn words(text: &str) -> Result<BTreeMap<String, String>> {
    let mut settings = BTreeMap::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek().is_none() {
            break;
        }
        let mut key = String::new();
        while let Some(c) = chars.next_if(|c| *c != '=' && !c.is_whitespace()) {
            key.push(c);
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.next() != Some('=') {
            bail!("it isn't a link like postgresql://user:password@host:5432/name, and it isn't a list like host=… dbname=…");
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let quoted = chars.next_if_eq(&'\'').is_some();
        let mut value = String::new();
        loop {
            match chars.next() {
                Some('\'') if quoted => break,
                Some('\\') => value.extend(chars.next()),
                Some(c) if !quoted && c.is_whitespace() => break,
                Some(c) => value.push(c),
                None if quoted => bail!("a quote in it isn't closed"),
                None => break,
            }
        }
        settings.insert(key, value);
    }
    if settings.is_empty() {
        bail!("it's empty");
    }
    Ok(settings)
}

fn decode(text: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((first, tail)) = rest.split_first() {
        if *first == b'%' {
            let code = tail.get(..2).and_then(|two| std::str::from_utf8(two).ok()).and_then(|two| u8::from_str_radix(two, 16).ok());
            bytes.push(code.context("a % in it isn't followed by two digits. A % in a password is written as %25")?);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(bytes).map_err(|_| anyhow!("it has letters that aren't valid text"))
}

pub fn encode(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    text.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The name of a table or view.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Name {
    pub schema: String,
    pub name: String,
}

impl Name {
    pub fn new(schema: &str, name: &str) -> Self {
        Self { schema: schema.into(), name: name.into() }
    }

    /// The way someone writes it in a file. Without a schema, it's in the one that Postgres looks in first.
    pub fn read(text: &str) -> Self {
        let (schema, name) = text.split_once('.').unwrap_or(("public", text));
        Self::new(schema, name)
    }

    pub fn sql(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.name))
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.schema == "public" { f.write_str(&self.name) } else { write!(f, "{}.{}", self.schema, self.name) }
    }
}

/// A table or view, the way it is at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Thing {
    /// What a view shows, as Postgres wrote it down. None for a table.
    pub definition: Option<String>,
    /// A materialized view: it has rows of its own, so Postgres counts who reads it.
    pub stored: bool,
    /// What a view reads.
    pub reads: BTreeSet<Name>,
    pub description: String,
    /// The descriptions of its columns.
    pub columns: BTreeMap<String, String>,
    /// How often anyone but Gremlin has read it.
    pub scans: i64,
    /// Changes whenever something is written in it, or when it's made again.
    pub version: String,
}

/// Everything in a database that someone could read from.
pub type Catalog = BTreeMap<Name, Thing>;

impl Name {
    fn of(row: &postgres::Row, at: usize) -> Result<Self> {
        Ok(Self { schema: row.try_get(at).map_err(refused)?, name: row.try_get(at + 1).map_err(refused)? })
    }
}

/// How often Gremlin itself has read every table. Otherwise someone who looks at a table while a step is
/// running would make it seem as if that step reads it.
#[derive(Default)]
pub struct Reads(Mutex<HashMap<u32, i64>>);

/// Looks at everything there is, without reading any of it.
pub fn catalog(client: &mut Client, own: &Reads) -> Result<Catalog> {
    // While this is locked, nobody adds something to the counts that isn't in here yet.
    let own = lock(&own.0);
    // The pieces of a partitioned table count as that table.
    let rows = client.query(
        "SELECT n.nspname::text, r.relname::text, c.oid, r.relkind IN ('v', 'm'),
                coalesce(s.seq_scan, 0) + coalesce(s.idx_scan, 0),
                concat_ws(' ', c.oid, pg_relation_filenode(c.oid), c.relnatts,
                          (SELECT md5(string_agg(a.xmin::text, ' ' ORDER BY a.attnum)) FROM pg_attribute a
                           WHERE a.attrelid = c.oid AND a.attnum > 0 AND c.relkind <> 'v'),
                          coalesce(s.n_tup_ins, 0) + coalesce(s.n_tup_upd, 0) + coalesce(s.n_tup_del, 0),
                          (SELECT w.xmin::text FROM pg_rewrite w WHERE w.ev_class = c.oid AND w.rulename = '_RETURN')),
                CASE WHEN r.relkind IN ('v', 'm') THEN pg_get_viewdef(r.oid, true) END,
                obj_description(r.oid, 'pg_class'), r.relkind = 'm'
         FROM pg_class c
         JOIN pg_class r ON r.oid = coalesce(pg_partition_root(c.oid), c.oid)
         JOIN pg_namespace n ON n.oid = r.relnamespace
         LEFT JOIN pg_stat_all_tables s ON s.relid = c.oid
         WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
           AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
           AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = r.oid AND d.deptype = 'e')
         ORDER BY c.oid",
        &[],
    );
    let mut catalog = Catalog::new();
    for row in rows.map_err(refused)? {
        let (oid, scans, version): (u32, i64, String) = (row.get(2), row.get(4), row.get(5));
        let thing = catalog.entry(Name::of(&row, 0)?).or_default();
        thing.definition = row.get(6);
        thing.description = row.get::<_, Option<String>>(7).unwrap_or_default();
        thing.stored = row.get(8);
        thing.scans += scans - own.get(&oid).copied().unwrap_or(0);
        thing.version = format!("{} {version}", thing.version).trim_start().into();
    }
    drop(own);
    let rows = client.query(
        "SELECT DISTINCT vn.nspname::text, v.relname::text, tn.nspname::text, t.relname::text
         FROM pg_rewrite w
         JOIN pg_class v ON v.oid = w.ev_class AND v.relkind IN ('v', 'm')
         JOIN pg_namespace vn ON vn.oid = v.relnamespace
         JOIN pg_depend d ON d.classid = 'pg_rewrite'::regclass AND d.objid = w.oid
                         AND d.refclassid = 'pg_class'::regclass AND d.refobjid <> v.oid
         JOIN pg_class t ON t.oid = coalesce(pg_partition_root(d.refobjid), d.refobjid)
         JOIN pg_namespace tn ON tn.oid = t.relnamespace",
        &[],
    );
    for row in rows.map_err(refused)? {
        let (view, table) = (Name::of(&row, 0)?, Name::of(&row, 2)?);
        if let Some(thing) = catalog.get_mut(&view) {
            thing.reads.insert(table);
        }
    }
    let rows = client.query(
        "SELECT n.nspname::text, c.relname::text, a.attname::text, d.description
         FROM pg_description d
         JOIN pg_class c ON c.oid = d.objoid AND d.classoid = 'pg_class'::regclass
         JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.objsubid
         WHERE d.objsubid > 0 AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'",
        &[],
    );
    for row in rows.map_err(refused)? {
        if let Some(thing) = catalog.get_mut(&Name::of(&row, 0)?) {
            thing.columns.insert(row.get(2), row.get(3));
        }
    }
    Ok(catalog)
}

/// Reads something without being able to change anything, and remembers that this was Gremlin.
pub fn reading<T>(
    client: &mut Client,
    own: &Reads,
    limit: Option<Duration>,
    work: impl FnOnce(&mut Transaction) -> Result<T>,
) -> Result<T> {
    let mut all = client.build_transaction().read_only(true).start().map_err(refused)?;
    let millis = limit.map_or(0, |limit| limit.as_millis());
    // Helpers of a large query keep their own counts, which would be missed here.
    all.batch_execute(&format!("SET LOCAL statement_timeout = {millis}; SET LOCAL max_parallel_workers_per_gather = 0"))
        .map_err(refused)?;
    let result = {
        // A part of its own, because after an error nothing else works in the same one.
        let mut part = all.transaction().map_err(refused)?;
        let result = work(&mut part);
        match &result {
            Ok(_) => part.commit().map_err(refused)?,
            Err(_) => part.rollback().map_err(refused)?,
        }
        result
    };
    let counts = "SELECT relid, coalesce(seq_scan, 0) + coalesce(idx_scan, 0) FROM pg_stat_xact_all_tables
                  WHERE coalesce(seq_scan, 0) + coalesce(idx_scan, 0) > 0";
    let mine: Vec<(u32, i64)> = all.query(counts, &[]).map_err(refused)?.iter().map(|row| (row.get(0), row.get(1))).collect();
    {
        let mut own = lock(&own.0);
        all.commit().map_err(refused)?;
        // Otherwise Postgres can wait a while before it adds them up.
        client.batch_execute("SELECT pg_stat_force_next_flush()").map_err(refused)?;
        for (table, scans) in mine {
            *own.entry(table).or_default() += scans;
        }
    }
    result.map_err(|error| match limit {
        Some(limit) if is(&error, &SqlState::QUERY_CANCELED) => {
            anyhow!("This took longer than {} seconds, so Gremlin stopped it. A table is quicker to look at than a view.", limit.as_secs())
        }
        _ => error,
    })
}

/// How many rows there are in a table, or in a query in brackets with a name behind it.
pub fn count(client: &mut impl GenericClient, from: &str) -> Result<u64> {
    let row = client.query_one(&format!("SELECT count(*) FROM {from}"), &[]).map_err(refused)?;
    Ok(row.get::<_, i64>(0).unsigned_abs())
}

/// The plan of a query, which Postgres gives as JSON.
struct Plan(Json);

impl<'a> FromSql<'a> for Plan {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Self(serde_json::from_slice(raw)?))
    }

    fn accepts(kind: &Type) -> bool {
        *kind == Type::JSON
    }
}

/// The tables that a query reads, also by way of views. Nothing is read to find out.
pub fn tables(client: &mut Client, sql: &str) -> Result<BTreeSet<Name>> {
    fn find(plan: &Json, found: &mut BTreeSet<Name>) {
        match plan {
            Json::Object(part) => {
                if let (Some(schema), Some(name)) = (part.get("Schema"), part.get("Relation Name")) {
                    found.insert(Name::new(schema.as_str().unwrap_or_default(), name.as_str().unwrap_or_default()));
                }
                part.values().for_each(|value| find(value, found));
            }
            Json::Array(all) => all.iter().for_each(|value| find(value, found)),
            _ => {}
        }
    }
    let mut all = client.build_transaction().read_only(true).start().map_err(refused)?;
    // Asked in this way, it can only be one statement.
    let row = all.query_one(&format!("EXPLAIN (VERBOSE, FORMAT JSON) SELECT * FROM {sql}"), &[]).map_err(refused)?;
    let mut found = BTreeSet::new();
    find(&row.try_get::<_, Plan>(0).map_err(refused)?.0, &mut found);
    // The pieces of a partitioned table count as that table, as they do in the catalog.
    let pieces = all.query(
        "SELECT n.nspname::text, c.relname::text, rn.nspname::text, r.relname::text
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_class r ON r.oid = pg_partition_root(c.oid) JOIN pg_namespace rn ON rn.oid = r.relnamespace
         WHERE c.relispartition AND c.relkind IN ('r', 'p', 'f')",
        &[],
    );
    for row in pieces.map_err(refused)? {
        if found.remove(&Name::of(&row, 0)?) {
            found.insert(Name::of(&row, 2)?);
        }
    }
    Ok(found)
}

/// How many rows a view has, if that doesn't take too long to find out.
pub fn quick_count(client: &mut Client, own: &Reads, from: &str) -> Result<u64> {
    reading(client, own, Some(LOOK_LIMIT), |t| count(t, from))
}

/// The columns of a table or query, and the number of the type of each.
fn describe(t: &mut Transaction, from: &str) -> Result<Vec<(Column, u32)>> {
    let statement = t.prepare(&format!("SELECT * FROM {from}")).map_err(refused)?;
    let types: Vec<u32> = statement.columns().iter().map(|column| column.type_().oid()).collect();
    let names = t.query("SELECT format_type(o, NULL) FROM unnest($1::oid[]) WITH ORDINALITY AS t(o, i) ORDER BY i", &[&types]);
    let kinds = names.map_err(refused)?.into_iter().map(|row| row.get::<_, String>(0));
    let named = statement.columns().iter().zip(kinds).zip(types);
    Ok(named.map(|((column, kind), oid)| (Column { name: column.name().into(), kind }, oid)).collect())
}

/// Several columns of a query can have the same name, so they get other ones for a moment.
fn numbered(from: &str, columns: usize) -> String {
    let names: Vec<String> = (0..columns).map(|i| format!("c{i}")).collect();
    format!("(SELECT * FROM {from}) AS numbered({})", names.join(", "))
}

/// The first rows of a table, or of a query in brackets with a name behind it.
pub fn look(client: &mut Client, own: &Reads, from: &str, limit: usize) -> Result<Rows> {
    reading(client, own, Some(LOOK_LIMIT), |t| {
        let columns: Vec<Column> = describe(t, from)?.into_iter().map(|(column, _)| column).collect();
        if columns.is_empty() {
            return Ok(Rows { columns, rows: Vec::new(), more: false });
        }
        let cells: Vec<String> = (0..columns.len()).map(|i| format!("left(c{i}::text, {CELL_LIMIT})")).collect();
        let sql = format!("SELECT {} FROM {} LIMIT {}", cells.join(", "), numbered(from, columns.len()), limit + 1);
        let mut rows = texts(t, &sql)?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok(Rows { columns, rows, more })
    })
}

/// The answer to a question in which everything is text.
fn texts(t: &mut Transaction, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
    let rows = t.query(sql, &[]).map_err(refused)?;
    rows.iter().map(|row| (0..row.len()).map(|i| row.try_get(i).map_err(refused)).collect()).collect()
}

/// Type, range, distinct values and share of empty values for every column. This is for databases of
/// Gremlin's own, because it lets Postgres look at a large table first.
pub fn profile(client: &mut Client, own: &Reads, name: &Name, rows: Option<u64>) -> Result<Vec<Vec<Option<String>>>> {
    let from = name.sql();
    let is_table = "SELECT relkind IN ('r', 'm', 'p') FROM pg_class WHERE oid = to_regclass($1)";
    let is_table = client.query_opt(is_table, &[&from]).map_err(refused)?.and_then(|row| row.get(0)).unwrap_or(false);
    let estimate = is_table && rows.is_some_and(|rows| rows as f64 > LARGE);
    let mut estimates: HashMap<String, f64> = HashMap::new();
    if estimate {
        client.batch_execute(&format!("ANALYZE {from}")).map_err(refused)?;
        let sql = "SELECT attname::text, n_distinct::float8 FROM pg_stats WHERE schemaname = $1 AND tablename = $2";
        for row in client.query(sql, &[&name.schema, &name.name]).map_err(refused)? {
            // Below zero, it's a share of the rows.
            let distinct: f64 = row.get(1);
            estimates.insert(row.get(0), if distinct < 0.0 { -distinct * rows.unwrap_or(0) as f64 } else { distinct });
        }
    }
    reading(client, own, Some(LOOK_LIMIT), |t| {
        let columns = describe(t, &from)?;
        let types: Vec<u32> = columns.iter().map(|(_, oid)| *oid).collect();
        // Not every type has an order, and some can't even be compared.
        let ways = t.query(
            "SELECT CASE WHEN y.typcategory IN ('S', 'E') OR EXISTS (
                             SELECT 1 FROM pg_proc p WHERE p.proname = 'min' AND p.prokind = 'a' AND p.pronamespace = 'pg_catalog'::regnamespace
                             AND p.proargtypes[0] = coalesce(nullif(y.typbasetype, 0), y.oid)) THEN 'order'
                         WHEN y.typname IN ('bool', 'uuid') THEN 'text' ELSE 'none' END
             FROM unnest($1::oid[]) WITH ORDINALITY AS t(o, i) JOIN pg_type y ON y.oid = t.o ORDER BY i",
            &[&types],
        );
        let ways: Vec<String> = ways.map_err(refused)?.iter().map(|row| row.get(0)).collect();
        let parts = columns.iter().zip(&ways).enumerate().flat_map(|(i, ((column, _), way))| {
            let (low, high) = match way.as_str() {
                "order" => (format!("min(c{i})::text"), format!("max(c{i})::text")),
                "text" => (format!("min(c{i}::text)"), format!("max(c{i}::text)")),
                _ => ("NULL::text".into(), "NULL::text".into()),
            };
            let distinct = match estimates.get(&column.name) {
                Some(known) => format!("'{known:.0}'::text"),
                None if way == "none" => format!("count(DISTINCT c{i}::text)::text"),
                None => format!("count(DISTINCT c{i})::text"),
            };
            let empty = format!("(100.0 * count(*) FILTER (WHERE c{i} IS NULL) / greatest(count(*), 1))::float8::text");
            [format!("left({low}, 80)"), format!("left({high}, 80)"), distinct, empty]
        });
        let parts: Vec<String> = parts.collect();
        if parts.is_empty() {
            return Ok(Vec::new());
        }
        // One row can hold 1,664 values.
        let mut found = Vec::new();
        for some in parts.chunks(1_600) {
            found.extend(texts(t, &format!("SELECT {} FROM {}", some.join(", "), numbered(&from, columns.len())))?.remove(0));
        }
        let about = columns.into_iter().zip(found.chunks(4).map(<[_]>::to_vec).collect::<Vec<_>>());
        Ok(about.map(|((column, _), rest)| [Some(column.name), Some(column.kind)].into_iter().chain(rest).collect()).collect())
    })
}

/// Interrupts whatever these connections are doing.
pub fn halt(address: &Address, clients: &[Client]) -> Halt {
    let tokens: Vec<_> = clients.iter().map(Client::cancel_token).collect();
    let (address, busy) = (address.clone(), Arc::new(AtomicBool::new(false)));
    Box::new(move || {
        // It takes a connection of its own to ask for this, so it's done to one side.
        if busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (tokens, address, busy) = (tokens.clone(), address.clone(), busy.clone());
        thread::spawn(move || {
            for token in tokens {
                let _ = match Safety::of(&address.settings) {
                    Ok(Safety::Off) | Err(_) => token.cancel_query(NoTls),
                    Ok(safety) => match safety.connector(address.setting("sslrootcert")) {
                        Ok(connector) => token.cancel_query(connector),
                        Err(_) => continue,
                    },
                };
            }
            thread::sleep(Duration::from_millis(200));
            busy.store(false, Ordering::SeqCst);
        });
    })
}

/// A database that Gremlin made, and that it can throw away.
pub struct Own {
    server: Address,
    pub name: String,
    pub reads: Reads,
    /// Connections that nobody uses right now.
    idle: Mutex<Vec<Client>>,
}

impl Own {
    pub fn new(server: Address, name: &str) -> Self {
        Self { server, name: name.into(), reads: Reads::default(), idle: Mutex::default() }
    }

    pub fn server(&self) -> &Address {
        &self.server
    }

    /// What a program needs to work in this database.
    pub fn address(&self) -> Result<Address> {
        Address::parse(&self.server.with_database(&self.name))
    }

    /// Checks whether it's there. The answer is the word that was left in it when it was made.
    pub fn find(&self) -> Result<Option<String>> {
        let mut client = self.server.connect(None).with_context(|| format!("Can't get into the Postgres at {}", self.server.place()))?;
        self.find_with(&mut client)
    }

    fn find_with(&self, client: &mut Client) -> Result<Option<String>> {
        let version = client.query_one("SELECT current_setting('server_version_num')::int, current_setting('server_version')", &[]);
        let version = version.map_err(refused)?;
        if version.get::<_, i32>(0) < OLDEST {
            bail!("The Postgres at {} is version {}. Gremlin needs 15 or newer.", self.server.place(), version.get::<_, String>(1));
        }
        let sql = "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1";
        let Some(row) = client.query_opt(sql, &[&self.name]).map_err(refused)? else { return Ok(None) };
        let word = row.get::<_, Option<String>>(0).and_then(|about| Some(about.strip_prefix(MARK)?.trim().to_string()));
        word.map(Some).with_context(|| {
            format!("There's a database called {} at {}, and Gremlin didn't make it. Rename it first.", self.name, self.server.place())
        })
    }

    /// Makes it, and leaves this word in it. If it's there already, it's thrown away first. The last word that we
    /// left in it says whether it's still ours: a copy of this computer would use the same name.
    pub fn make(&self, word: &str, last: &str) -> Result<()> {
        let mut client = self.server.connect(None).with_context(|| format!("Can't get into the Postgres at {}", self.server.place()))?;
        lock(&self.idle).clear();
        lock(&self.reads.0).clear();
        let name = quote_ident(&self.name);
        // Only what Gremlin made itself is ever dropped.
        if let Some(found) = self.find_with(&mut client)? {
            let busy = "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND backend_type = 'client backend'";
            if (last.is_empty() || found != last) && client.query_one(busy, &[&self.name]).map_err(refused)?.get::<_, i64>(0) > 0 {
                bail!(
                    "Something else is working in {} at {}, such as a Gremlin on another computer with the same name. Stop that first.",
                    self.name,
                    self.server.place()
                );
            }
            client.batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)")).map_err(refused)?;
        }
        client.batch_execute(&format!("CREATE DATABASE {name}")).map_err(|error| {
            let error = refused(error);
            if is(&error, &SqlState::INSUFFICIENT_PRIVILEGE) {
                return anyhow!("The login for the Postgres at {} isn't allowed to make databases. Give it CREATEDB.", self.server.place());
            }
            error.context(format!("Can't make a database at {}", self.server.place()))
        })?;
        let mark = client.batch_execute(&format!("COMMENT ON DATABASE {name} IS {}", quote_text(&format!("{MARK} {word}"))));
        mark.map_err(|error| {
            // Without the mark, nobody would dare to touch it any more.
            let _ = client.batch_execute(&format!("DROP DATABASE {name}"));
            refused(error)
        })
    }

    pub fn connect(&self) -> Result<Client> {
        self.server.connect(Some(&self.name)).with_context(|| format!("Can't get into {} at {}", self.name, self.server.place()))
    }

    /// Does something with a connection that may have been used before.
    pub fn with<T>(&self, work: impl FnOnce(&mut Client) -> Result<T>) -> Result<T> {
        let mut idle = std::mem::take(&mut *lock(&self.idle));
        let used =
            std::iter::from_fn(|| idle.pop()).find_map(|mut client| client.is_valid(Duration::from_secs(1)).is_ok().then_some(client));
        lock(&self.idle).append(&mut idle);
        let mut client = match used {
            Some(client) => client,
            None => self.connect()?,
        };
        let result = work(&mut client);
        if !client.is_closed() {
            lock(&self.idle).push(client);
        }
        result
    }

    pub fn catalog(&self, client: &mut Client) -> Result<Catalog> {
        catalog(client, &self.reads)
    }

    /// Waits until the connections that a step made are gone, because Postgres only then knows everything
    /// that it did. Anyone who stays longer than this keeps going.
    pub fn settle(&self, client: &mut Client, limit: Duration) -> Result<bool> {
        let others =
            "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND backend_type = 'client backend' AND application_name <> $2";
        let start = Instant::now();
        loop {
            if client.query_one(others, &[&self.name, &OWN_NAME]).map_err(refused)?.get::<_, i64>(0) == 0 {
                return Ok(true);
            }
            if start.elapsed() > limit {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    /// Ends every connection that isn't Gremlin's.
    pub fn evict(&self, client: &mut Client) -> Result<()> {
        let sql = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                   WHERE datname = $1 AND backend_type = 'client backend' AND application_name <> $2";
        client.execute(sql, &[&self.name, &OWN_NAME]).map(drop).map_err(refused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(text: &str) -> Vec<(String, String)> {
        Address::parse(text).unwrap().settings.into_iter().collect()
    }

    fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
        all.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn reads_connections_the_way_people_write_them() {
        let link = "postgresql+psycopg2://me:p%40ss%2Fw@db.example:6432/sales?sslmode=require&options=-c%20a%3Db";
        let all = [("dbname", "sales"), ("host", "db.example"), ("options", "-c a=b"), ("password", "p@ss/w"), ("port", "6432")];
        assert_eq!(settings(link), pairs(&[all.as_slice(), &[("sslmode", "require"), ("user", "me")]].concat()));
        assert_eq!(settings("postgres://[::1]:5433/x"), pairs(&[("dbname", "x"), ("host", "::1"), ("port", "5433")]));
        assert_eq!(settings("postgres:///x?host=/run/pg"), pairs(&[("dbname", "x"), ("host", "/run/pg")]));
        assert_eq!(settings("postgres://a,b:6000/"), pairs(&[("host", "a,b"), ("port", "5432,6000")]));
        // A password with an @ that someone forgot to encode still works everywhere else, so here too.
        assert_eq!(settings("postgres://me:a@b@host/x")[2], ("password".into(), "a@b".into()));
        assert_eq!(settings(r"host=a password='it\'s one' port = 1"), pairs(&[("host", "a"), ("password", "it's one"), ("port", "1")]));
    }

    #[test]
    fn says_whats_wrong_without_the_password() {
        for bad in ["mysql://me:hunter2@host/x", "hunter2", "host=a password='hunter2", "", "postgres://me:hunter2%@host/x"] {
            let error = format!("{:#}", Address::parse(bad).unwrap_err());
            assert!(!error.contains("hunter2"), "{error}");
        }
        let address = Address::parse("postgres://me:hunter2@host/x").unwrap();
        assert_eq!(format!("{address:?}"), "Address(host:5432)");
    }

    #[test]
    fn another_database_is_written_the_same_way() {
        let other = |text: &str| Address::parse(text).unwrap().with_database("new_one");
        assert_eq!(other("postgresql+asyncpg://me:p%40@h:1/old?ssl=true"), "postgresql+asyncpg://me:p%40@h:1/new_one?ssl=true");
        assert_eq!(other("postgres://h"), "postgres://h/new_one");
        assert_eq!(other("postgres:///old?host=/tmp&dbname=older&%64bname=oldest"), "postgres:///new_one?host=/tmp");
        let words = other("host=h dbname=old password='a b'");
        assert_eq!(words, "host=h dbname=old password='a b' dbname='new_one'");
        assert_eq!(Address::parse(&words).unwrap().setting("dbname"), Some("new_one"));
    }

    #[test]
    fn a_connection_can_be_written_like_another_one() {
        let like = |ours: &str, other: &str| Address::parse(ours).unwrap().with_database_like("new", Some(other));
        assert_eq!(like("postgres://me:p%40@h/a", "postgresql+psycopg2://x:y@prod/b"), "postgresql+psycopg2://me:p%40@h/new");
        assert_eq!(like("postgres://me:p%40@h/a", "host=prod dbname=b"), "dbname='new' host='h' password='p@' port='5432' user='me'");
        let link = like("host=/run/pg user=me password='p&w'", "postgresql+asyncpg://prod/b");
        assert_eq!(link, "postgresql+asyncpg:///new?host=%2Frun%2Fpg&password=p%26w&user=me");
        assert_eq!(settings(&link), settings("host=/run/pg user=me password='p&w' dbname=new"));
        assert_eq!(like("postgres://h/a", "Server=somewhere;Database=else"), "postgres://h/new");
    }

    #[test]
    fn knows_how_careful_to_be() {
        let safety = |text: &str| Safety::of(&Address::parse(text).unwrap().settings).ok();
        assert_eq!(safety("postgres://h"), Some(Safety::IfPossible));
        assert_eq!(safety("postgres://h?sslmode=disable"), Some(Safety::Off));
        let usual = if usual_root().is_some() { Safety::Trusted } else { Safety::Encrypted };
        assert_eq!(safety("postgres://h?sslmode=require"), Some(usual));
        assert_eq!(safety("postgres://h?sslmode=require&sslrootcert=ca.pem"), Some(Safety::Trusted));
        assert_eq!(safety("postgres://h?sslmode=verify-full"), Some(Safety::Verified));
        assert_eq!(safety("postgres://h?sslrootcert=system"), Some(Safety::Verified));
        assert_eq!(safety("postgres://h?sslrootcert=system&sslmode=require"), None);
        assert_eq!(safety("postgres://h?sslmode=verify"), None);
        assert!(Address::parse("postgres://h?sslcert=me.pem&sslkey=me.key").is_err());
    }

    #[test]
    fn recognizes_the_way_to_a_postgres() {
        for yes in [
            "postgresql+asyncpg://me@prod/live",
            "postgres://me:%@prod/live",
            "jdbc:postgresql://prod/live",
            "host=prod dbname=live user=writer",
            "host = prod user = writer",
            "dbname=live",
            "service=prod",
            "host=prod dbname=live password='abc://xyz'",
            "host=prod application_name=postgres://loader",
            "Host=prod;Username=writer;Database=live",
            "DRIVER={PostgreSQL Unicode};SERVER=prod;DATABASE=live",
        ] {
            assert!(is_address(yes), "{yes}");
        }
        for no in [
            "blue",
            "",
            "a=b",
            "mysql://me@prod/live",
            "DRIVER={ODBC Driver 18};SERVER=till;DATABASE=shop",
            "host=mail port=25",
            "https://postgres.example/",
        ] {
            assert!(!is_address(no), "{no}");
        }
    }

    #[test]
    fn a_name_without_a_schema_is_in_public() {
        assert_eq!(Name::read("orders"), Name::new("public", "orders"));
        assert_eq!(Name::read("silver.orders").to_string(), "silver.orders");
        assert_eq!(Name::read("public.orders").to_string(), "orders");
        assert_eq!(Name::new("a\"b", "c").sql(), "\"a\"\"b\".\"c\"");
    }
}
