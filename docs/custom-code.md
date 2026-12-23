# A pipeline of your own code

Your pipeline doesn't have to use dbt. If it's scripts that fill tables and views in Postgres, Gremlin can run those and show what they make: every table is a machine, and the belts between them are what Postgres saw your code read and write.

![A pipeline as a factory. A pump called SQL Server feeds three bronze tables. Belts go on from there to the silver tables and the views in marts, and every schema has its name on the ground.](cafe.webp)

This works today: building, checking, and walking around in it. Attacks, releases and the daily refresh come next. [The plan](postgres.md) says how.

You need Postgres 15 or newer, and Linux or macOS. [Harbour Café](../examples/harbour-cafe/README.md) is an example to try it with.

## The idea

**Your code decides.** Gremlin starts your own commands, in your order, and doesn't change your code. It only gives them another database to work in: one that it made itself and can throw away, with the same schemas and table names. So `silver.orders` in your SQL just works there.

## gremlin.yml

One small file in the folder of your project says how your pipeline runs:

```yaml
name: sales
database: TARGET_DB          # the setting that your code reads its Postgres connection from
build_on: GREMLIN_DB         # the setting with a Postgres where Gremlin may make databases
targets:
  prod: PROD_DB              # the setting with production

steps:
  - name: tables
    run: python run_sql.py sql/tables.sql
    once: true               # only in a new database
  - name: load
    run: python load.py
    from: SQL Server         # brings in data from another system
  - name: silver
    run: python run_sql.py sql/silver
  - name: marts
    run: python run_sql.py sql/marts

checks:
  silver.orders:
    id: [unique, not_null]
    status:
      - accepted_values: [open, paid]
    customer_id:
      - relationships: {to: silver.customers, field: id, severity: warn}
  checks/no_negative_amounts.sql: silver.orders
```

The file has the names of settings, never the connections themselves, so it can go into git. Gremlin looks for the settings in the terminal and in a file called `.env`. Does your code read the parts of a connection from separate settings? Then write `database: {host: DB_HOST, port: DB_PORT, name: DB_NAME, user: DB_USER, password: DB_PASSWORD}`. The same goes for a target.

Then:

```bash
gremlin open <path>         # the world
gremlin run <path>          # the same without the world: exits with 1 when something fails
gremlin run <path> --load   # also loads new raw data
gremlin run <path> --full-refresh   # starts over with a new, empty database
```

### Steps

| | |
| --- | --- |
| `name`, `run` | What it's called, and the command. It runs in the folder of the project, with `sh` |
| `from` | The system that it gets raw data from. Loading can be slow, so this step only runs when you ask for it, when its code changed, or in a new database |
| `once: true` | Only runs in a new database, such as a script that makes the tables. When it changes, Gremlin starts over with a new database |
| `uses` | The settings with another Postgres that this step needs, such as `uses: CRM_DB`. Every other step can't reach it |
| `only: release` | It does something that can't be tried out, such as sending mail. Gremlin leaves it out |

The other steps run every time, one after another. When one fails, or a check on what it made does, everything after it waits. That goes for raw data too: if a check finds something wrong in it, the steps after it wait until you load it again or change the check.

A step that was stopped or failed halfway runs again the next time. If it's one with `once`, that takes a new database.

### Checks

These are the four that dbt has, and they look for the same rows: `unique`, `not_null`, `accepted_values` and `relationships`. For anything else, write a query that finds the rows that are wrong, and say which table it's about. With `severity: warn`, a check only warns. For a query of your own, that's `checks/no_negative_amounts.sql: {table: silver.orders, severity: warn}`.

A check waits until no later step writes in the tables that it looks at.

## How Gremlin knows what a step does

You don't have to list the tables. Before and after every step, Gremlin asks Postgres which tables were written and which were read. When a step reads several tables and writes several, the SQL in your code says which one went where. If that doesn't say it either, Gremlin draws a belt from everything that the step read, instead of hiding one.

Before a step has run for the first time, all you see is the step itself.

- A step that only writes to files or another system stays a machine of its own.
- Postgres also counts rows that a step wrote and then took back again (`ROLLBACK`). Such a step looks as if it fills that table.
- A step has to be done when its command is. Gremlin ends whatever it left running, unless that made itself independent on purpose.
- When the files behind a step change, its machines say so. Gremlin finds those files by itself: the ones named in the command, what they import, and the folders and files that the code names. If your code puts a file name together in a way that Gremlin can't follow, it doesn't notice that this file changed. It still runs the new version.

## Your databases stay the way they are

While a step runs, the setting in `database` leads to Gremlin's own database. The settings in `targets` and `build_on` lead nowhere. So does every other setting that looks like the way to a Postgres, unless the step `uses` it. The settings that Postgres' own programs use (`PGHOST` and so on) also lead to Gremlin's database.

Gremlin itself never connects to a target, and never to the system behind `from`. Only your own load step does that, with the login that you give it. One that can only read is best.

**What it can't stop:**

- **A connection from somewhere else,** such as one that's written into the code, in a file of its own, or in the settings of a container. The step would really work in that database. Let every connection come from a setting before you use Gremlin.
- **Another way to read `.env`.** Gremlin refuses code that lets that file win from the settings it's given, such as `load_dotenv(override=True)` or `source .env`, when there's a way to a Postgres in there. It knows the usual ways, not every possible one.
- **A connection in parts** that `gremlin.yml` doesn't mention, such as `CRM_HOST` and `CRM_NAME`. Nothing says that those belong to a Postgres. If one of them is a target, put it in `targets`.
- **Other databases on the server in `build_on`.** Your steps get the same login as Gremlin. One that names a database by itself, such as `psql -d shop`, ends up in that one. So use a server without anything else that matters, or a login that can only make databases. Gremlin says so when a target is on the same server with the same login.

And a step really does what it does. If it calls another system or sends mail, that happens in every run. Mark those with `only: release`.

## What it leaves behind

- On the Postgres in `build_on`: one database for each copy of a project, called `gremlin_`, the name of the project and eight letters and numbers. It stays there, so the next run can go on from the raw data. After you move or rename the folder of the project, it gets a new one. Gremlin only removes a database that has its own mark in it, and only to make a new one. To get rid of it, drop it yourself.
- In the project: `.gremlin/pipeline.json` with what every step read and wrote, and how it went. The passwords in your settings are taken out of the errors, output and code that Gremlin shows or saves.

Your raw data ends up in that Postgres. Pick one where it's allowed to be. If it's on another computer, put `sslmode=verify-full` in the connection. [The security notes](../SECURITY.md) say why.

## What it can't do yet

- The gremlin's attacks, the launch pad, `deploy`, `undo` and `refresh`. For now they're only for dbt projects.
- Run two steps at the same time, or start a run by itself every day.

It was tested on Linux with Postgres 17, and with made-up data in place of a SQL Server. Nobody has tried it yet with a real SQL Server, on a Mac or with very large tables.
