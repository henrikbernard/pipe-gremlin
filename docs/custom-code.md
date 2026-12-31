# A pipeline of your own code

Your pipeline doesn't have to use dbt. If it's scripts that fill tables and views in Postgres, Gremlin can run those and show what they make: every table is a machine, and the belts between them are what Postgres saw your code read and write.

![A pipeline as a factory. A pump called SQL Server feeds three bronze tables. Belts go on from there to the silver tables and the views in marts, and every schema has its name on the ground.](cafe.webp)

You can build it, check it, let the gremlin break copies of your raw data, and [release it to production](#releases) all at once, with a way back. Does dbt do a part of the work? Then it's [one of the steps](#dbt-as-one-of-the-steps).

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
gremlin deploy <path> --target prod    # shows what would change in production, and does it if you agree
gremlin undo <path> --target prod      # puts back what was there before the last release
gremlin refresh <path> --target prod   # for every day: the version that's live, with today's data
gremlin releases <path> --target prod  # everything that was released
```

### Steps

| | |
| --- | --- |
| `name`, `run` | What it's called, and the command. It runs in the folder of the project, with `sh` |
| `from` | The system that it gets raw data from. Loading can be slow, so this step only runs when you ask for it, when its code changed, when an earlier step wrote another file for it, or in a new database |
| `once: true` | Only runs in a new database, such as a script that makes the tables. When it changes, Gremlin starts over with a new database |
| `uses` | The settings with another Postgres that this step needs, such as `uses: CRM_DB`. Every other step can't reach it |
| `only: release` | It does something that can't be tried out, such as sending mail. It only runs in production, right after a deploy or a refresh |
| `dbt` | The folder of a dbt project, instead of a command. [This is how](#dbt-as-one-of-the-steps) |

The other steps run every time, one after another. When one fails, or a check on what it made does, everything after it waits. That goes for raw data too: if a check finds something wrong in it, the steps after it wait until you load it again or change the check.

A step that was stopped or failed halfway runs again the next time. If it's one with `once`, that takes a new database.

**A step with `from` should only bring data in.** What's made from that data needs a step of its own. The gremlin breaks what came in and runs everything after it again, and it can't do that with half a step.

**A step has to say that it failed,** by ending with an exit code other than 0. Python does that by itself when nothing catches the error. `psql` only does it with `-v ON_ERROR_STOP=1`, and a shell script goes on after an error unless it says `set -e`.

### Checks

These are the four that dbt has, and they look for the same rows: `unique`, `not_null`, `accepted_values` and `relationships`. For anything else, write a query that finds the rows that are wrong, and say which table it's about. With `severity: warn`, a check only warns. For a query of your own, that's `checks/no_negative_amounts.sql: {table: silver.orders, severity: warn}`.

A check waits until no later step writes in the tables that it looks at.

### dbt as one of the steps

Often a script loads the raw data and dbt does the rest. Then dbt gets a step of its own, with the folder of its project instead of a command:

```yaml
steps:
  - name: load
    run: python load.py
    from: SQL Server
  - name: models
    dbt: transform           # the folder with dbt_project.yml. For the folder that gremlin.yml is in, that's "."
  - name: report
    run: python report.py
```

Gremlin starts your own dbt for that step, and dbt decides what it makes. Every model, seed and snapshot is a machine with its own tests, and the belts go on from the tables of one step to those of the next. You need dbt 1.8 or newer with `dbt-postgres`. If that isn't the `dbt` on your `PATH`, `GREMLIN_DBT` in the terminal says which one it is. What's good to know about [dbt on Postgres](postgres.md#trying-it) counts here too. This is different:

- **The other steps bring in the raw data,** so Gremlin copies nothing. When dbt has a source that no step makes, its machine says so. A release does have it, because production does.
- **`profiles.yml` says which schema dbt builds in, not on which server.** Gremlin takes the output that dbt takes by itself. For a release, that's the one with the same name as the target in `gremlin.yml`, or the only one there is. If it always has to be the same one, name it in the step, such as `target: warehouse`. A step that reads what dbt made has to look in that same schema.
- **A `role` in `profiles.yml` doesn't count.** Everything that's new in production belongs to the login of the target, like what your other steps make. Gremlin says so before you confirm.
- **Tests on models belong in dbt.** When one fails, dbt doesn't build what comes after it, and the steps after dbt wait. A check in `gremlin.yml` on a table of dbt's works too. It gets its turn when dbt is done, so it only stops the steps after it.
- **dbt tests when it builds, and not again after that.** When a later step changes a table that dbt tested, what dbt said about it stands. Gremlin tells you which step and which tables that is. What has to be right at the end needs a check in `gremlin.yml`. And when you only run a step before dbt, such as with `--select load`, dbt's tests on what that brings in wait until dbt runs again.
- **dbt reads its project before the first step runs.** A step can still write a model or a seed for it, and dbt takes that along when it gets its turn. But when another model refers to something that isn't there yet, dbt can't read the project at all. So put one there to begin with.
- **There's one step like this in a pipeline,** and it's the whole project: `dbt build`. For all of it, use `--select models`, or `--select step.models` when there's a model with that name as well.
- **Don't start dbt with `run`.** It would work in the database that `profiles.yml` names, also when that's the real one. So Gremlin refuses that, unless the server and the database in there come from the settings that lead to its own, such as `PGHOST` and `PGDATABASE`, or the ones after `database` in `gremlin.yml`. It also refuses it when it can't tell which `profiles.yml` that would be. With `only: release` it's fine, because then it has to be the real one.

## Attacks

Would anything notice if tomorrow's raw data is broken? Run the factory, go to a raw table and press `X`. That shows what the gremlin can do to it, and the button there lets it loose. It copies the database that it made for your code, breaks that one table in the copy, and runs every step after the load again. Then it compares what's at the end of the line with a run on good data, and looks at what noticed:

- a check in `gremlin.yml`,
- a step that stopped with an error,
- or Postgres itself, when the broken rows don't fit in the table.

A step that makes no table counts as a check when it stops with an error. The gremlin can't see what it already sent out by then.

You see what got through, down to the rows, and a check that would have noticed. [The README](../README.md#what-the-gremlin-is-for) says what the results mean. `gremlin attack` does the same for every raw table, or for one with `--select bronze.orders`. It leaves out what only helps the load, such as a list of the tables to fetch.

Good to know:

- **Your steps really run,** once for every attack and three times on good data. What they do outside the database is real too, such as writing a file, filling a foreign table, or changing something in a system that they `use`.
- **dbt decides itself how far broken data gets.** Its tests count as checks, and it only builds what comes after the broken table, with incremental tables from scratch. [More about attacks with dbt](postgres.md#attacks). When only a hook uses a raw table, or a macro that looks something up in there, dbt doesn't say what comes of that. Then the gremlin leaves that table alone. When something else shows it too, it says that an attack can do more than you see.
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

## Releases

`gremlin deploy --target prod`, or the launch pad in the world (`L`), goes the same way as [with dbt](deploying.md): rehearse, attack, look, confirm, swap. This is what's different with your own code.

1. **Rehearse.** On the Postgres in `build_on`, Gremlin makes a copy of production as it is at that moment, and runs all your steps on it, the ones with `from` too. So you see what tonight's run would make, also when your code adds rows instead of replacing them. Steps with `once` only run when production doesn't have their tables yet.
2. **Look and confirm.** You see which tables and views would change, how many rows come and go, and whatever else changes: schemas, types, functions, and who gets to read what. You type the name of the target.
3. **Swap.** Everything changes in one transaction. Whoever reads production sees all of the old version or all of the new one. A table that keeps its columns and rules stays where it is, and only the rows that differ go in and out, so nobody has to wait. The exception is a table with a foreign key, or one that a foreign key points at: whoever reads that, or anything else that has to make way, waits until its rows are in. A table with another shape is made next to the old one, and the two change places at the very end, which takes a moment.
4. **Run what's left.** Steps with `only: release` run now, with production's own connection. If one fails, the release stays out. Gremlin says so and exits with 1.

`--no-attacks` skips the attacks. They take five minutes at most, plus the one that it's working on then. `--full-refresh` starts with an empty database instead of a copy, so tables that collect rows start over. With dbt as one of the steps, it does what it does in dbt: incremental models start over, a seed can get other columns, and everything else goes on from what production has.

**Only the difference between production and the rehearsal goes in.** Tables, views, functions and rows that your steps don't touch stay out of it.

**Let your scheduler start `gremlin refresh --target prod`** instead of your own scripts. It runs the version that you confirmed last, not the files that you're editing, and only changes production when every step and every check is fine. Otherwise production keeps yesterday's tables, and the command exits with 1. If your scripts still run by themselves as well, they overwrite the release with whatever version they are. With dbt as one of the steps, the scheduler also has to know where dbt is, and a refresh stops when dbt would now make or read other tables than you confirmed. [With dbt alone](postgres.md#releases) that's the same, and that guide says more about it.

### What it needs

- A login for the target that owns the tables that change, can read what your steps read, and may make schemas in that database. Gremlin says what's missing before you confirm, with the command that gives it.
- The right to read what's behind a view, but only when that matters. If someone else made a view on a table that the login can't read, the copy gets the rows of that view. Those rows don't follow what your steps do. So a release stops when they read the view and also change something that it shows. With a materialized view that's no problem, because its rows only change when someone refreshes it. If your own steps made a materialized view on such a table, it has no rows in the copy, because Postgres can only fill it from that table. So a release stops when something reads it or gives it another shape, such as an index. Otherwise it keeps its rows in production.
- Postgres 15 or newer on both sides. The best rehearsal is on the same version as production.
- Time and room. The copy has the rows of every table that your code mentions. Other tables are in it without rows. When it turns out that a step reads one of those, Gremlin starts over with it.

### What stops a release

- A step or a check that fails. Every check runs, also on tables that no step changed that day.
- **A view of someone else that would break.** Views that other people made on your tables keep working and keep their rights, also when a step drops the table with `CASCADE`. If one uses a column that goes away, the release stops and says which view that is. When a table gets another shape, such as a new column, the views on it have to be made again. Only whoever owns a view can do that, so Gremlin says it before you confirm when your login can't. The same goes for anything else that hangs on a table that has to make way, such as a function that returns its rows.
- Something that Gremlin can't move exactly, when it changes: a table in partitions or with parents, one with rules for who sees which rows, or a type that gets other values. If your steps leave it alone, it's no problem.
- A release that couldn't be undone. Gremlin tries the swap and the undo first, on a copy of production without rows.
- Production changed between the rehearsal and the confirmation, or your files did. When another program has a table open that has to make way, Gremlin says which one and waits, for ten minutes at most.

### Undo

`gremlin undo --target prod` puts back exactly what the last release changed, also in one transaction. You can go back three releases. If something else changed those tables or functions since, it stops and names them. To go back further, use `--from <number>`, which runs an older version of your code again.

It doesn't take back what a step with `only: release` did, a schema, type or function that someone else uses by now, or an extension. A sequence that something else took numbers from since then goes on where it is. And Postgres can't put back the rows of a materialized view, so that's made again from its query.

### Good to know

- **Rights that your steps give or take away go along,** such as `GRANT SELECT`. Only when the Postgres in `build_on` doesn't know who someone is, Gremlin can't see that they lost something. `ALTER DEFAULT PRIVILEGES` doesn't go along. Tables that are made again keep the rights that people have in production. When a new table can't be read by someone who can read everything around it, Gremlin says so.
- **Comments on tables, views, columns and functions go along,** also when nothing else about them changes. A comment on a schema that's already there, a key or an index doesn't.
- **Files that your steps write,** such as a list of what was loaded, are written in a copy of the project. They get to the project itself when the release goes out. Hidden files and `.env` aren't copied: there, your steps work with the real ones. The same goes for files over 50 MB, and for what comes after the first gigabyte or 20,000 files, unless the disk can copy those in an instant, as Btrfs and XFS do. If a step writes in the real one, Gremlin says so. If it throws one away, that only happens when the release goes out. A folder with more than 200,000 files is always the real one, and Gremlin says that too. A file that your steps write is no part of a version, also when there's code in it.
- **What belongs to a version** is every file that git knows and code that it doesn't know yet, or without git all the code. Gremlin keeps that for every deploy, without `.env`. With dbt as one of the steps, everything that dbt reads belongs to it as well, such as the packages that you installed, but never `profiles.yml`.
- **A table that gets a new time in every row,** such as `_loaded_at`, changes as a whole every day. That takes longer, and the last three versions of all its rows stay in production for an undo.
- **A materialized view of someone else** on a table that gets another shape is made again, with the rows that its query gives then. Gremlin says so before you confirm.
- **Keys and indexes can keep their old name.** When only the name is different, the table stays as it is.
- **What's gone after the rehearsal isn't always gone in production.** When a step makes a table or a schema again with `CASCADE`, whatever needs it or is in it goes along. Tables, views and functions that this pipeline didn't make stay in production, and Gremlin says which ones.
- **Some hints need messages in English.** If the Postgres in `build_on` writes them in another language (`lc_messages`), a release stops just the same, but Gremlin can't always say which right or role is missing.
- **A step with `once` that you change** doesn't run again in production. When it makes a table with more columns now, Gremlin says how to add them.

## How Gremlin knows what a step does

You don't have to list the tables. Before and after every step, Gremlin asks Postgres which tables were written and which were read. When a step reads several tables and writes several, the SQL in your code says which one went where. For dbt, its own project says that. If that doesn't say it either, Gremlin draws a belt from everything that the step read, instead of hiding one.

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

While a step runs, the setting in `database` leads to Gremlin's own database. The settings in `targets` and `build_on` lead nowhere. So does every other setting that looks like the way to a Postgres, unless the step `uses` it. With dbt as one of the steps, that goes for the settings that `profiles.yml` takes a server or a password from as well. The settings that Postgres' own programs use (`PGHOST` and so on) also lead to Gremlin's database.

Gremlin itself never connects to the system behind `from`. Only your own load step does that, with the login that you give it. One that can only read is best.

It only connects to a target for a release. The rehearsal reads production in a transaction that can't write. Only a release that you confirmed, an undo or a refresh changes it, and the steps with `only: release`, which do whatever is in them.

**What it can't stop:**

- **A connection from somewhere else,** such as one that's written into the code, in a file of its own, or in the settings of a container. The step would really work in that database. Let every connection come from a setting before you use Gremlin.
- **dbt, when your code tells it where `profiles.yml` is** in a way that Gremlin can't read, such as with a name that it puts together, and Gremlin doesn't see either that it starts dbt. Then dbt works in the database that's in that file. The same goes for a dbt that doesn't get the settings of the step, such as one in a container. Any other one only finds a `profiles.yml` that Gremlin looked at, or none, and then the step fails and says why. A step with `dbt` never works in another database.
- **A connection in the database itself.** If your code makes a foreign server, or uses `dblink` with an address in it, that leads to wherever it says.
- **Another way to read `.env`.** Gremlin refuses code that lets that file win from the settings it's given, such as `load_dotenv(override=True)` or `source .env`, when there's a way to a Postgres in there. The same goes for code that it can't read, or that's bigger than 4 MB. It knows the usual ways, not every possible one. It doesn't look for this in SQL, which has to start another program to do that, such as with `\!` in `psql`.
- **A connection in parts** that `gremlin.yml` doesn't mention, such as `CRM_HOST` and `CRM_NAME`. Nothing says that those belong to a Postgres. If one of them is a target, put it in `targets`.
- **Other databases on the server in `build_on`.** Your steps get the same login as Gremlin. One that names a database by itself, such as `psql -d shop`, ends up in that one. So use a server without anything else that matters, or a login that can only make databases. Gremlin needs no other rights. It says so when a target is on the same server with the same login.
- **What you save while a step is already running.** Gremlin looks at the code and at `.env` right before every step, not after that.

And a step really does what it does. If it calls another system or sends mail, that happens in every run, every attack and every rehearsal. Mark those with `only: release`.

## What it leaves behind

- On the Postgres in `build_on`: one database for each copy of a project, called `gremlin_`, the name of the project and eight letters and numbers. It stays there, so the next run can go on from the raw data. After you move or rename the folder of the project, it gets a new one. Gremlin only removes a database that has its own mark in it, and only to make a new one. To get rid of it, drop it yourself.
- While the gremlin attacks: three copies of that database, with `_good`, `_control` and `_trial` at the end of the name. They're gone when it's done or when you stop it. If there's no time for that, because the computer goes down or you press Ctrl+C twice, Gremlin removes them the next time it starts.
- During a rehearsal: up to three databases that start with `gremlin_` and have `_r` and eight letters and numbers in their name. One has a copy of production's rows. The attacks make three more. They're gone when the release is out, when you throw it away, when Gremlin ends, or after an hour. What a crash leaves behind goes with the next rehearsal.
- In production: the schema `gremlin` with the list of releases, and a schema such as `gremlin_7` for each of the last three, with what an undo needs.
- In the project: `.gremlin/releases` with the code of every deploy, and `.gremlin/pipeline.json` with what every step read and wrote, and how it went. The passwords in your settings are taken out of the errors, output and code that Gremlin shows or saves.

Your raw data ends up in the Postgres in `build_on`, and for a release so does production's. Pick one where that's allowed to be. If it's on another computer, put `sslmode=verify-full` in the connection. [The security notes](../SECURITY.md) say why.

## What it can't do yet

- Run two steps at the same time, or start a refresh by itself every day. Let cron or a systemd timer do that.
- Release to another kind of database than Postgres.
- Work with more than one dbt project in a pipeline, or bring in raw data for dbt that none of the steps loads.
- Show you where a problem starts, or let you try a change before you run it. `F`, `I`, `T`, `gremlin fix` and `gremlin try` only work for dbt projects on DuckDB [so far](fixing.md#what-comes-next).

It was tested on Linux with Postgres 17, with production on Postgres 16 as well, and with made-up data in place of a SQL Server. With two tables of five million rows, a refresh in which one of them changed as a whole took about two minutes on a laptop, 15 seconds of that for the steps. Someone who kept reading from two of the tables that changed as a whole never waited longer than 50 milliseconds, including the time to connect. GitHub runs the tests on a Mac as well. Nobody has tried it yet with a real SQL Server or with larger tables than that.
