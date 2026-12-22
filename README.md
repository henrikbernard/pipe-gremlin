# Pipe Gremlin

This branch holds two versions: [the rebuild](#the-rebuild), where you walk around inside your own dbt project, and [the Python app](#the-python-app) it will replace.

## The rebuild

Your dbt project becomes a factory. Raw tables are mines, models are machines, checks are gates, and the belts carry as much as your tables really hold. You walk through it with a gremlin that leads you to whatever is broken.

You need [Rust](https://rustup.rs) 1.90 or newer, Node.js 22 and a C++ compiler. The first build also compiles DuckDB, which takes several minutes.

```bash
make open                                  # builds everything and opens the example
engine/target/release/gremlin open <path>  # opens your own dbt project
```

The [example](examples/harbour-bikes/README.md) has a mistake in its data for you to find and fix.

| Key | |
| --- | --- |
| `W` `A` `S` `D` or arrows | Walk. Hold `Shift` to run |
| `E` | Look inside the machine next to you: rows, checks, SQL and columns |
| `R` | Run the factory, or stop it |
| `G` | Ask the gremlin for the next problem |
| `/` | Find a machine and travel to it |

Keep your own editor open next to it. The factory follows every file you save.

`gremlin run <path>` builds and checks a project without the world, and exits with 1 when something fails.

### What happens to your data

Gremlin runs your project on DuckDB and builds in its own database, `.gremlin/workshop.duckdb` in the project folder. It opens the database in your `profiles.yml` read-only, and only while it needs it. `dbt build` keeps working on the same project. Deploying to production isn't here yet.

### What it understands

Models (view, table, incremental with `append`, `delete+insert` or a plain `merge`, ephemeral), seeds, sources, exposures, your own macros, variables, and generic and singular tests with `where` and `severity`. It says so when a project uses something it can't run yet: dbt packages, snapshots, Python models, hooks, unit tests, some incremental settings, or a warehouse other than DuckDB. Where dbt refuses something, so does Gremlin: a green factory should also be green in production.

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
