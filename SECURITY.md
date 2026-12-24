# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in Pipe Gremlin, please open a private security advisory on GitHub rather than filing a public issue.

## The Rebuild (`gremlin open`)

- It listens on `127.0.0.1` only, and answers only to a random key that changes on every start. The key is in the printed link, after the `#`, so the browser never sends it as part of an address. The page keeps it for that tab only and not in a cookie, because browsers share cookies between all ports of a computer. Don't share the link: whoever has it can read your data and release to production. The browser that Gremlin opens itself goes through `.gremlin/open.html`, a page that only you can read, with a link that works only once. Links on a command line would be visible to other users of the computer.
- Requests with another host name or from another website are refused.
- **Running a project runs its code** with your own rights. For a dbt project that's its SQL, just like `dbt build`, and DuckDB can read and write files. For a project with `gremlin.yml` it's every command in that file, and those can do anything you can. So only run projects you trust. Opening the world runs nothing until you press `R`, let the gremlin attack or rehearse a release.
- **Your own code on Postgres** gets a database that Gremlin made for it. The settings that lead to another Postgres lead nowhere while it runs, unless a step says that it uses one. This prevents accidents. It's not a jail: a connection that's written into the code, or into a foreign server that the code makes, still works, and the steps have the same login as Gremlin on the server where it builds. [The guide](docs/custom-code.md#your-databases-stay-the-way-they-are) has the whole list.
- A connection to Postgres is encrypted when the server can do that, as with `psql`. Only `sslmode=verify-full` also checks that it's really the server you asked for. Use that for a server on another computer.
- Gremlin reads `.env` in the project. It takes the passwords that it finds in your settings out of the errors, output and code that it shows or saves. It can't recognise one that your code gets from somewhere else, and it shows the rows of your tables as they are.
- For a dbt project, the databases in `profiles.yml` are attached read-only, except for the moment in which a deploy, an undo or a refresh changes production. For a deploy or an undo, someone has to type the name of the target. A refresh only repeats a version that was confirmed that way. This prevents accidents. It doesn't stop a program that runs under your own account, because that can do whatever you can.
- Results, rehearsals and the tables that a release replaced are stored in `.gremlin/` in the project, in a folder only you can open. They can hold copies of production data. The gremlin's attacks only change copies in that same folder, and those are deleted afterwards. A check it suggests never contains a value from your data that dbt or Gremlin would run as code. With your own code, the copy of your raw data is in the Postgres where Gremlin builds, for everyone who can read that database. The attacks happen in copies of it on the same server, for the same people, and Gremlin drops those afterwards.

## The Python App: Operational Security Notes

- **Local-first binding:** By default, Pipe Gremlin binds to `127.0.0.1:8765`. Do not expose the server directly to untrusted networks without authentication and reverse-proxy TLS termination.
- **Other websites:** The server rejects changes sent by other web origins and, when bound to loopback, requests under any other hostname. Behind a reverse proxy, list the public origin, such as `https://pipes.example.com`, in `PIPE_GREMLIN_ALLOWED_ORIGINS` (comma-separated). `/api/webhooks/<id>` accepts any origin.
- **Python transform execution:** Python transforms execute user-authored Python code in a child subprocess with a configurable timeout (`PIPE_GREMLIN_PY_TIMEOUT`). Treat Python node code with the same trust boundary as local scripts.
- **Provider keys** can be supplied per draft or through `OPENAI_API_KEY`, `GEMINI_API_KEY` and `ANTHROPIC_API_KEY`. Server keys are available for requests from users with edit permission. The editor clears the key on submission. Prompts and proposed SQL are saved and visible to workspace readers. Keep credentials and sensitive values out of both.
- **ClickHouse passwords** are cached in server memory after successful discovery for a matching workspace, host, port, user and database across environments. They are absent from exported designs. Restrict access to the source account and restart the server to clear the cache.
- **Shared access** uses simulated roles from request headers. Only allow trusted users. A development run can access local files and write to configured external destinations. Review generated SQL, Python and export settings before running.
