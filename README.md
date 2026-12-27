# Pipe Gremlin

This repository holds two versions: [the rebuild](#the-rebuild), where you walk around inside your own data pipeline, and [the Python app](#the-python-app) it will replace.

## The rebuild

Your data pipeline becomes a factory. Raw tables are mines, models are machines, checks are gates, and the belts carry as much as your tables really hold. It works with dbt projects on DuckDB and [on Postgres](docs/postgres.md#dbt-on-postgres), with [your own scripts on Postgres](#without-dbt), and with [both in one pipeline](docs/custom-code.md#dbt-as-one-of-the-steps). You walk through it with a gremlin that leads you to whatever is broken. When it works, you send it to production from the launch pad.

![A dbt project as a factory. The gremlin stands next to a table with a red lamp and says that 51 of its rows have a station_id that matches nothing.](docs/world.webp)

You need [Rust](https://rustup.rs) 1.90 or newer, Node.js 22 and a C++ compiler. The first build also compiles DuckDB, which takes several minutes.

```bash
make open                                  # builds everything and opens the example
engine/target/release/gremlin open <path>  # opens your own project
```

The [example](examples/harbour-bikes/README.md) has a mistake in its data for you to find and fix.

| Key | |
| --- | --- |
| `W` `A` `S` `D` or arrows | Walk. Hold `Shift` to run |
| `E` | Look inside the machine next to you: rows, checks, code and columns |
| `R` | Run the factory, or stop it |
| `G` | Ask the gremlin for the next problem |
| `X` | At raw data: let the gremlin break a copy, or see what got through. With [your own code](#without-dbt), it first shows you what it can do |
| `L` | Go to the launch pad: see what would change in production, release it, or undo a release |
| `/` | Find a machine and travel to it |

Keep your own editor open next to it. The factory follows every file you save.

`gremlin run <path>` builds and checks a project without the world, and exits with 1 when something fails.

### What the gremlin is for

A green check only tells you that today's data is fine. Would you notice if tomorrow's isn't? Walk up to a raw table and press `X`. The gremlin breaks a copy of it: rows that arrive twice or not at all, columns that disappear, empty values, numbers that are 100 times too big. After each attack it rebuilds everything that comes after the table and compares the result with an undamaged run.

| Result | |
| --- | --- |
| Nobody noticed | Broken data reached the end of the line and no check went off |
| Noticed too late | A check went off, but a table, view or dashboard at the end already had the broken data |
| Caught | A check, or a build or step that failed, kept it away from the end of the line |
| Harmless | Nothing at the end of the line changed |
| Not clear | Nobody can tell, for example because it got to something that the gremlin can't see into. It says why |

The end of the line is everything that nothing else is made from. People may look at something before that as well, so the gremlin also says how far it got.

Open an attack to see the broken rows, what changed because of them and, where Gremlin has one, a check to paste into your project. Every check it suggests was tried on both versions: it's quiet on your real data and goes off on the broken copy. **Show on the map** lets you follow the broken data through the factory.

dbt's incremental tables are built from scratch for every attack. In real life they keep the rows they already have, so there an attack can do less, or stay longer.

After you change a table, run the factory again before you attack it. The results are gone when you close Gremlin. `gremlin attack <path>` does the same in the terminal after a `gremlin run`, for every raw table that something is made from, or for one with `--select <name>`. With `--minutes <number>` it starts no new attacks after that time. It exits with 1 when something went unnoticed, and also when it can't tell: when a result isn't clear, when a table couldn't be tried or no attack on it changed anything, or when there was no time for any attack.

### Taking it to production

`dbt build` changes production while it's still checking. Gremlin builds and checks everything next to production first and shows you what would change, down to the rows. Then it replaces all tables at once. Do it at the launch pad, or in the terminal:

| Command | |
| --- | --- |
| `gremlin deploy --target prod` | Shows what would change, and releases it when you type the name of the target. With `--dry-run` it only shows it |
| `gremlin undo --target prod` | Puts back what was there before the last release |
| `gremlin refresh --target prod` | Builds production again from today's raw data, with the version that's live. For cron: it asks nothing, and changes nothing when a check fails |
| `gremlin releases --target prod` | Lists everything that was released |

With dbt, `prod` is an output in your `profiles.yml`: a DuckDB file, or a database on Postgres. With [your own code](docs/custom-code.md#releases), it's one of the `targets` in `gremlin.yml`. [Deploying to production](docs/deploying.md) says what stops a release, how far you can go back, and what Gremlin can't do yet. On Postgres, [some of that is different](docs/postgres.md#releases).

### Without dbt

Is your pipeline a pile of Python and SQL that fills tables in Postgres (15 or newer)? Describe its steps in a small file called `gremlin.yml`. Gremlin then runs your own commands in a database that it can throw away, and asks Postgres what every step read and wrote. That's how it knows which machines there are and which belts go where. You don't have to change your code, as long as it gets its connection from a setting. Do your scripts load the raw data, and does dbt do the rest? Then your dbt project is [one of the steps](docs/custom-code.md#dbt-as-one-of-the-steps).

[A pipeline of your own code](docs/custom-code.md) says how. [Harbour Café](examples/harbour-cafe/README.md) is an example, from SQL Server by way of bronze and silver to views in `marts`. The gremlin attacks these pipelines as well: [this is how](docs/custom-code.md#attacks). And it goes to production from the same launch pad: [releases of your own code](docs/custom-code.md#releases).

### What happens to your data

This is about dbt projects by themselves. For your own code, with or without dbt, [it's in the guide](docs/custom-code.md#your-databases-stay-the-way-they-are).

With DuckDB, Gremlin runs your project itself and builds in its own database, `.gremlin/workshop.duckdb` in the project folder. With Postgres, it starts your own dbt in a database that it made on the server in `GREMLIN_DB`, and copies the raw tables that your project uses there, in a transaction that can't write. It opens the databases in your `profiles.yml` read-only, and only while it needs them. `dbt build` keeps working on the same project. The gremlin's attacks happen in copies next to that database, and those are deleted afterwards. The same goes for a rehearsal, which starts with a copy of what production has.

Only a release that you confirm, an undo or a refresh changes production. That also gives it a small extra schema, `gremlin`, with the list of releases. On Postgres, what an undo needs is in production too, in schemas such as `gremlin_7`.

### What it understands of dbt

Models (view, table, incremental with `append`, `delete+insert` or a plain `merge`, ephemeral), seeds, sources, exposures, your own macros, variables, and generic and singular tests with `where` and `severity`. It says so when a project uses something it can't run yet: dbt packages, snapshots, Python models, hooks, unit tests, some incremental settings, or a warehouse other than DuckDB or Postgres. On Postgres your own dbt does the work, so there you can use everything that `dbt-postgres` can do. Where dbt refuses something, so does Gremlin: a green factory should also be green in production.

### What it looks like is code, too

Scripts for Blender make all the machines, plants and people. You don't need Blender to use or build Gremlin, only to change them. [The models in the world](docs/models.md) says how.

## The Python app

Build a data pipeline on a shared 3D floor or 2D map. Engineers can connect sources, edit transforms and check real rows. Agents can propose SQL, diagnose failures and run the saved design. Pipe Gremlin uses Python 3.11+ and the bundled browser assets.

### Start locally

```bash
python3 -m pipe_gremlin serve
```

Open [the builder](http://127.0.0.1:8765). A fresh installation opens **My pipeline** with an empty floor. The workspace menu also contains a populated example. In an existing installation, choose **+ New pipeline** to start from scratch.

### From database to mart

1. In **Dev**, click **Database**, then click the floor. Give the asset a name.
   - For SQLite, enter a file path accessible to the server and choose **Discover Tables**. You can also upload a database file.
   - For ClickHouse, choose the HTTPS connector. Enter the host or IPv4 address, port (default 8443), database, user and password. Choose **Connect and discover tables**. Use a read-only account and a server certificate trusted by the Pipe Gremlin host. Reconnect after a server restart.
2. Pick a table and choose **Save & run** to load it. Check **Preview** and **Schema**. The connector reads the whole table into memory. For SQLite, a custom extract query can limit the rows.
3. Leave the source selected and place a **Transform**. With **Link to selected asset** enabled the builder creates the connection and a query referencing the input. Choose columns, enter aliases or set a filter, then choose **Replace SQL with these rules**. Review or edit the SQL and choose **Save & run**.
4. Add a **Mart** to the transform. It defaults to a gold table in the environment’s SQLite warehouse. You can edit the query to aggregate the data. Add a **Quality check** to enforce a contract or **Export** to write a file, an external SQLite table or a webhook.
5. Choose **Run pipeline** or delegate a build to the agent. Use **Runs** for failures, **Lineage** for dependencies and **Deploy** for a separate promotion to staging or production.

Drag assets to move them. Use **Connect assets** to wire existing assets or drag between ports in 2D. Press Esc to cancel placement. The builder also accepts CSV, JSON, REST APIs, webhooks, Python transforms and [tick](https://github.com/henrikbernard/tick) discovery snapshots.

### Work with agents

Select an input asset and choose **Ask agent**. Choose a provider and enter an API key for this request, or set a server environment variable before startup. You can change the model in the editor.

| Provider | Server variable |
| --- | --- |
| OpenAI (ChatGPT models) | `OPENAI_API_KEY` |
| Google Gemini | `GEMINI_API_KEY` |
| Anthropic Claude | `ANTHROPIC_API_KEY` |

For example, ask “Keep only paid orders, then build a mart with revenue by region.” The selected provider receives the prompt, input name and column names and types. Run the source first to supply its schema. The **Local summary** option counts rows and can group and sum named columns offline.

**Request SQL draft** adds a proposal to the shared activity list. Review the SQL and choose **Add to floor** or **Reject**. Accepted drafts add up to eight linked transforms and marts in development. Edit them like any other asset. The legacy `agents/forge` API uses local templates for direct creation.

**Ask agent to build** runs the saved design in Dev. Choose the entire pipeline or a target and its upstream dependencies. Check the listed assets before starting. Included exports write to their configured destinations, even in Dev. Building needs no model key. The activity list records the result and **Runs** shows the execution details.

The workspace agent API uses `POST /api/workspaces/<id>/agents/draft` with `source_id`, `prompt`, `provider` (`local`, `openai`, `gemini` or `anthropic`), optional `model` and optional `api_key`. Review the response before posting to `/api/agent-actions/<id>/apply` or `/reject`. For `POST /api/workspaces/<id>/agents/build`, send `{"scope":"all"}` or `{"scope":"upstream","target_node_id":"<id>"}`.

Keep the server on a trusted machine. Read [the security notes](SECURITY.md) before using real credentials or sharing access.

### CLI and verification

```bash
./bin/pipe-gremlin run --workspace ws_aether --env dev
./bin/pipe-gremlin deploy --workspace ws_aether --from dev --to staging -m "Release v1.1.0"
./bin/pipe-gremlin export --workspace ws_aether --env prod > pipeline.json
python3 -m unittest discover -s tests -v
for f in pipe_gremlin/static/js/*.js; do node --check "$f"; done
./blender/build_with_blender.sh
```
