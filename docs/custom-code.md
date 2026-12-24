# A pipeline of your own code

Your pipeline doesn't have to use dbt. If it's scripts that fill tables and views in Postgres, Gremlin can run those and show what they make: every table is a machine, and the belts between them are what Postgres saw your code read and write.

![A pipeline as a factory. A pump called SQL Server feeds three bronze tables. Belts go on from there to the silver tables and the views in marts, and every schema has its name on the ground.](cafe.webp)

This works today: building, checking, letting the gremlin break copies of your raw data, and walking around in it. Releases and the daily refresh come next. [The plan](postgres.md) says how.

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
gremlin attack <path>       # breaks copies of your raw data, to see what notices
```

### Steps

| | |
| --- | --- |
| `name`, `run` | What it's called, and the command. It runs in the folder of the project, with `sh` |
| `from` | The system that it gets raw data from. Loading can be slow, so this step only runs when you ask for it, when its code changed, when an earlier step wrote another file for it, or in a new database |
| `once: true` | Only runs in a new database, such as a script that makes the tables. When it changes, Gremlin starts over with a new database |
| `uses` | The settings with another Postgres that this step needs, such as `uses: CRM_DB`. Every other step can't reach it |
| `only: release` | It does something that can't be tried out, such as sending mail. Gremlin leaves it out |

The other steps run every time, one after another. When one fails, or a check on what it made does, everything after it waits. That goes for raw data too: if a check finds something wrong in it, the steps after it wait until you load it again or change the check.

A step that was stopped or failed halfway runs again the next time. If it's one with `once`, that takes a new database.

**A step with `from` should only bring data in.** What's made from that data needs a step of its own. The gremlin breaks what came in and runs everything after it again, and it can't do that with half a step.

**A step has to say that it failed,** by ending with an exit code other than 0. Python does that by itself when nothing catches the error. `psql` only does it with `-v ON_ERROR_STOP=1`, and a shell script goes on after an error unless it says `set -e`.

### Checks

These are the four that dbt has, and they look for the same rows: `unique`, `not_null`, `accepted_values` and `relationships`. For anything else, write a query that finds the rows that are wrong, and say which table it's about. With `severity: warn`, a check only warns. For a query of your own, that's `checks/no_negative_amounts.sql: {table: silver.orders, severity: warn}`.

A check waits until no later step writes in the tables that it looks at.

## Attacks

Would anything notice if tomorrow's raw data is broken? Run the factory, go to a raw table and press `X`. That shows what the gremlin can do to it, and the button there lets it loose. It copies the database that it made for your code, breaks that one table in the copy, and runs every step after the load again. Then it compares what's at the end of the line with a run on good data, and looks at what noticed:

- a check in `gremlin.yml`,
- a step that stopped with an error,
- or Postgres itself, when the broken rows don't fit in the table.

A step that makes no table counts as a check when it stops with an error. The gremlin can't see what it already sent out by then.

You see what got through, down to the rows, and a check that would have noticed. [The README](../README.md#what-the-gremlin-is-for) says what the results mean. `gremlin attack` does the same for every raw table, or for one with `--select bronze.orders`. It leaves out what only helps the load, such as a list of the tables to fetch.

Good to know:

- **Your steps really run,** once for every attack and three times on good data. What they do outside the database is real too, such as writing a file, filling a foreign table, or changing something in a system that they `use`.
- **The last run is on good data,** so a file that a step writes from scratch ends up the way it was. What it added to a log stays in there, and so does a file that it only writes when something is wrong. The gremlin says which files those are and stays out of them. If you stop it halfway, that last run doesn't happen. Run the factory again then.
- **Every attack starts with the same database, but not with the same files.** A step that remembers something in a file, such as the number of rows of the last time, takes that along to the next attack. Let it remember that in a table instead.
- **Only raw data gets broken:** the tables that the steps with `from` bring in, and the ones that are only filled once, such as a fixed list of countries. The steps that fill them don't run themselves, and neither do the ones with `only: release`. So this doesn't show what your load does when a column disappears in the other system.
- **Views pass broken data on right away.** If your marts are views, a check on a silver table notices it when it's already in the marts. A check on the raw table is in time, because the steps after it wait. Only a view that shows the raw table itself always has it first.
- **A check that compares the raw table with something from the load itself,** such as the number of rows that it wrote down, notices more here than in real life. If a row is already missing in the other system, the load doesn't count it either. When the SQL of the load says that this number comes from the raw table, the gremlin says "not clear" instead.
- **Postgres' own estimate of the number of rows** (`reltuples` or `n_live_tup`) is wrong in a new copy. A check has to count them itself.
- **A step that only takes new rows** skips a broken row when it has seen that one before. The gremlin only has rows that came in before, so it often calls an attack on those harmless. New rows with the same mistake could still get through.
- **The end of the line is everything that nothing else is made from.** A step that only counts the rows of your marts, such as for a log, makes nothing from them, so those marts are still at the end of the line. When a step takes more than that, such as for a report, the report is the end and the mart isn't anymore, although people may look at both. So the gremlin also says how far something got: "it got no further than marts.sales", or "noticed by unique on silver.orders, but it did get to marts.sales".
- **What changes by itself doesn't count,** such as a column with the time of the run. The gremlin runs everything twice on good data first, to know which columns those are. When a table has another number of rows every time, nobody can say what an attack did to it. The gremlin tells you which ones those are, and which ones it left out because they take more than two minutes to read through.
- **Not every attack has a clear result.** The gremlin says "not clear" when it would have to guess, and why:
  - A step or check took far longer than with good data, so the gremlin stopped it. It gets ten times as long, and a minute on top of that.
  - A step said that all is well, while Postgres took back what it did.
  - What stopped the attack also went wrong once with good data.
  - The broken data got to something at the end of the line that nobody can judge: a step that makes no table, a table with another number of rows every time, one that takes too long to read through, or one that's made by a step that the gremlin doesn't run. When a check noticed something as well, nobody knows whether that was in time.
  - Nothing noticed it, and in real life it would also get to a table that the load itself fills, such as a log with the number of rows. Nothing can be in time for that, so when a check did notice it, the result is "caught" all the same. The notes name that table.
  - Nothing noticed it, and it would only get somewhere in the next run. That happens when something is made from a table before the new rows are in there, for example to keep the old ones.
  - What noticed it also works with a table that the load makes from the raw one. That would be different in real life.
  - A step got its turn that never gets to the end with good data. It doesn't run with broken data then.
- **It takes a while.** An attack takes about as long as all the steps after the load. With a million raw rows that came to 7 seconds, 4.5 of them for the steps. `--minutes 10` starts no new attacks after ten minutes.
- **Close other programs that are connected** to that database first, such as `psql`. Postgres can't copy a database that's in use. Gremlin says which program it is.

## How Gremlin knows what a step does

You don't have to list the tables. Before and after every step, Gremlin asks Postgres which tables were written and which were read. When a step reads several tables and writes several, the SQL in your code says which one went where. If that doesn't say it either, Gremlin draws a belt from everything that the step read, instead of hiding one.

There are some exceptions, because not everything that a step reads goes into what it writes:

- A step with `from` often looks up what's there already, such as the newest row, in a table that it fills itself or that a later step fills. That only draws a belt when the SQL takes rows from there.
- Asking how far a table got before the step fills it draws no belt, and neither does making a table with the same columns as another one (`LIKE`).
- Belts never go in a circle. When a step works with what a later one left there in the last run, that's the belt that's missing.

Before a step has run for the first time, all you see is the step itself.

- A step that only writes to files or another system stays a machine of its own.
- Postgres also counts rows that a step wrote and then took back again (`ROLLBACK`). Such a step looks as if it fills that table.
- A step has to be done when its command is. Gremlin ends whatever it left running, unless that made itself independent on purpose.

### The files behind a step

When those change, its machines say so. Gremlin finds the files by itself: the ones named in the command, what they import, and the folders and files that the code names. If your code puts a file name together in a way that Gremlin can't follow, it doesn't notice that this file changed. It still runs the new version.

What a step writes itself, such as a log, is no change. Gremlin only sees that a file changed while the step ran, not who did it:

- **Did you save a file that a step reads while it ran?** Run that step again. If it's code, Gremlin says so itself. If it's data, it takes that for the work of the step.
- **Does a step write code,** such as SQL that it generates? If that file was there before Gremlin saw the step run, it says one more time that something changed. After the second run it knows better.
- **Does a step write a file that a load after it brings in?** Then that load runs too, whenever there's something else in the file and you run the whole factory.

For one step, it looks at no more than 2,000 files with code and 400 others. In a folder with more than 20,000 files, it doesn't look at the rest.

## Your databases stay the way they are

While a step runs, the setting in `database` leads to Gremlin's own database. The settings in `targets` and `build_on` lead nowhere. So does every other setting that looks like the way to a Postgres, unless the step `uses` it. The settings that Postgres' own programs use (`PGHOST` and so on) also lead to Gremlin's database.

Gremlin itself never connects to a target, and never to the system behind `from`. Only your own load step does that, with the login that you give it. One that can only read is best.

**What it can't stop:**

- **A connection from somewhere else,** such as one that's written into the code, in a file of its own, or in the settings of a container. The step would really work in that database. Let every connection come from a setting before you use Gremlin.
- **A connection in the database itself.** If your code makes a foreign server, or uses `dblink` with an address in it, that leads to wherever it says.
- **Another way to read `.env`.** Gremlin refuses code that lets that file win from the settings it's given, such as `load_dotenv(override=True)` or `source .env`, when there's a way to a Postgres in there. The same goes for code that it can't read, or that's bigger than 4 MB. It knows the usual ways, not every possible one. It doesn't look for this in SQL, which has to start another program to do that, such as with `\!` in `psql`.
- **A connection in parts** that `gremlin.yml` doesn't mention, such as `CRM_HOST` and `CRM_NAME`. Nothing says that those belong to a Postgres. If one of them is a target, put it in `targets`.
- **Other databases on the server in `build_on`.** Your steps get the same login as Gremlin. One that names a database by itself, such as `psql -d shop`, ends up in that one. So use a server without anything else that matters, or a login that can only make databases. Gremlin needs no other rights. It says so when a target is on the same server with the same login.
- **What you save while a step is already running.** Gremlin looks at the code and at `.env` right before every step, not after that.

And a step really does what it does. If it calls another system or sends mail, that happens in every run and in every attack. Mark those with `only: release`.

## What it leaves behind

- On the Postgres in `build_on`: one database for each copy of a project, called `gremlin_`, the name of the project and eight letters and numbers. It stays there, so the next run can go on from the raw data. After you move or rename the folder of the project, it gets a new one. Gremlin only removes a database that has its own mark in it, and only to make a new one. To get rid of it, drop it yourself.
- While the gremlin attacks: three copies of that database, with `_good`, `_control` and `_trial` at the end of the name. They're gone when it's done or when you stop it. If there's no time for that, because the computer goes down or you press Ctrl+C twice, Gremlin removes them the next time it starts.
- In the project: `.gremlin/pipeline.json` with what every step read and wrote, and how it went. The passwords in your settings are taken out of the errors, output and code that Gremlin shows or saves.

Your raw data ends up in that Postgres. Pick one where it's allowed to be. If it's on another computer, put `sslmode=verify-full` in the connection. [The security notes](../SECURITY.md) say why.

## What it can't do yet

- The launch pad, `deploy`, `undo` and `refresh`. For now they're only for dbt projects.
- Run two steps at the same time, or start a run by itself every day.

It was tested on Linux with Postgres 17, and with made-up data in place of a SQL Server. Nobody has tried it yet with a real SQL Server, on a Mac or with very large tables.
