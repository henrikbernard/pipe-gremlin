# Deploying to production

`dbt build` changes production while it's still checking. It replaces a table, runs that table's checks, and goes on to the next one. When a check fails halfway, the broken table is already live. In the example project, with its deliberate mistake fixed, 8 of the gremlin's 69 attacks end that way: noticed, but too late.

Gremlin turns it around. It builds and checks everything next to production first. Only when all of it is good does production change, all at once.

```text
rehearse  →  attack  →  look and confirm  →  swap  →  undo, if you want
```

This guide is about dbt projects on DuckDB files. dbt on Postgres [can't be released yet](postgres.md#dbt-on-postgres). [Your own code on Postgres](custom-code.md#releases) goes the same way, with the same commands and the same launch pad. That guide says what's different there.

## How a deploy goes

You pick a target from `profiles.yml` by name, such as `prod`. Gremlin never guesses which one is production. In the terminal it's `gremlin deploy --target prod`. In the world, press `L`: that takes you to the launch pad behind the factory, where a rocket is built while the release is.

1. **Rehearse.** Gremlin builds a copy of your project with the settings and the raw data of the target, in a temporary database. Production is open read-only. Incremental tables start from a copy of the ones in production, so they keep their history.
2. **Attack.** The gremlin breaks copies of the raw tables in this release, for five minutes at most. You can skip this.
3. **Look.** You see what would change: tables that are new, changed or the same, rows before and after, columns that come and go, some of the rows themselves, and the attacks that got through. When nobody can tell what some attacks would do, it says so and names the first three for each table. Tables in the same place that aren't in the project are listed and left alone, as in dbt. In the world you can walk through the whole release.
4. **Confirm.** You type the name of the target.
5. **Swap.** Gremlin saves the current tables, then replaces all of them in one transaction. Whoever reads production sees the old version or the new one, never a mix.

`gremlin deploy --target prod --dry-run` stops after step 3.

A table is the same when its definition and all of its rows are. Rows in another order only count when the model asks for an order. If production already has everything, there's nothing to confirm.

## What stops a deploy

- A table that can't be built, or a check that fails. Warnings are shown, and don't stop it. Attacks that got through don't stop it either: you see them, and they're recorded. A gate that nobody gets through is soon switched off.
- Anything in the project that Gremlin can't run yet, or a project that writes to more than one database. DuckDB can't change two databases in one transaction.
- A model that uses the name of its database as text, such as `'{{ this }}'` or `current_database()`, that looks up what's in its database, or that makes a query out of text with `query()`. During the rehearsal that database has another name, so the result could be different.
- A view that would ask for something else in production. When DuckDB writes down a view, it leaves out the name of its database: `prod.a.b` becomes `a.b`. If a column or a `WITH` in there is called `prod` too, that can be another `a.b`. For the same reason, write `prod.main.orders` instead of `prod.orders` in a view.
- A column without a name of its own that DuckDB calls after the database, such as `max(prod.main.orders.id)`. During the rehearsal it's called something else. Give it a name with `AS`.
- A model that reads a table of its own project by its full name, such as `prod.main.orders` instead of `{{ ref('orders') }}`, when this release changes that table. The rehearsal would have used the old one.
- A model that reads from a database or schema that the rehearsal can't find, such as `dev.main.orders` in a release for `prod`. Use `source()` for raw data.
- A table in production that Gremlin can't save exactly, such as one with a foreign key, or a working view that this version of DuckDB couldn't make again. There would be no way back.
- A table that doesn't fit in the format of production's database file. A file from before DuckDB 1.5 can't have a `VARIANT` column, for example.
- The project, or a table that would be replaced, changed between the rehearsal and the confirmation. So did a view, if it stopped working. What you confirm is what goes out, also when you go on editing while Gremlin waits for another program.
- Not enough disk space.
- Another program has the database open. A DuckDB file can't be changed while a dashboard reads it. Gremlin names the program and waits for it, up to 30 seconds.

## Undo

Every swap first saves what it replaces. `gremlin undo --target prod`, or **Undo** at the launch pad, puts that back in one transaction and removes the tables that the release had added. You can go back three releases this way. If something else has changed those tables since, undo stops and names them. After an update of Gremlin that brings another version of DuckDB, it can't see whether someone changed values or views. Then it says so before you confirm.

To go back further, deploy an older version of the project again with `--from <number>`, or **Use again** at the launch pad. Gremlin keeps the project files of every deploy. Undo never touches the files you're working on. `gremlin releases --target prod` lists everything that was released.

## Every day after that

New raw data arrives every day, so production has to be rebuilt every day. `gremlin refresh --target prod` takes the last version you confirmed, not the files you're editing now, and goes through the same rehearsal and swap, without the attacks. It doesn't ask anything, because you already confirmed that version. After undoing a deploy, it uses the version before it again. When a check fails, production keeps yesterday's tables and the command exits with 1.

A refresh only replaces the tables that the confirmed release made, in the same database file. If `profiles.yml` or an environment variable now points it somewhere else, even at a copy of production, it stops.

Let cron or a systemd timer run it. Gremlin has no scheduler of its own.

## Keeping it safe

- One function in the engine may write to production. Everything else opens it read-only, and nothing else in Gremlin reads it while that function is at work.
- Neither the gremlin nor an AI agent gets a button for it. A confirmation belongs to one rehearsal, works once and expires after an hour. In a terminal, only someone who types can give it. This prevents accidents. It can't stop a program that already runs under your own account.
- Each swap adds a line to `gremlin.releases` in the production database, in the same transaction: number, time, git commit, tables, and the attacks that got through. So what it says is live is always what's live. It also has checksums of what Gremlin keeps in `.gremlin/releases`: the project files, the saved tables and what's known about them. If something changed those files, Gremlin doesn't use them.
- From `profiles.yml`, Gremlin shows and saves the names of the targets, their files and their schemas. Nothing else, and never a password. It doesn't copy the file itself.
- Rehearsals and saved tables are copies of production data on the computer that deploys, in `.gremlin`, a folder only you can open. A rehearsal is thrown away when it's released, when Gremlin ends, or after an hour.

## Older versions of DuckDB

Gremlin has DuckDB 2.0.1 inside. It keeps production's database file in the format it has, so other programs with an older DuckDB can still read it and load data into it. A new file gets the format of DuckDB 1.0, unless a table needs a newer one.

DuckDB 1.0 itself has one problem with files that a newer version wrote, also after `dbt build`: a column with nothing but empty lists. It can't read that table. When it saves something in the same file, it crashes, and that table is empty afterwards. DuckDB 1.1 solved this.

DuckDB remembers a view in its own words, and those differ from version to version. Gremlin sees through nearly all of that. If an older DuckDB built production, the first release can still replace a view or two that give the same as before.

## What was tested

With DuckDB 2.0.1 on Linux:

| Question | Result |
| --- | --- |
| Is it really all or nothing? | Gremlin was killed 75 times, half of them right around the swap. 41 times production still had the old version, 34 times it had the new one, never a mix. Ctrl+C at 12 moments and a full disk at 7 moments also left the old version or the new one. A power cut isn't tested |
| Is it what dbt would have made? | Yes. In three projects, every table and view was the same as after `dbt build --target prod`: after the first deploy, after changing models and, in two of them, after refreshes with new raw data (dbt 1.12.8, dbt-duckdb 1.12.0) |
| Does undo bring back exactly what was there? | Yes, for three releases in a row. DuckDB writes down a view with `VALUES` in other words each time that it's made again, but it gives the same rows |
| How long is production closed? | Almost 4 seconds for 8 tables of 5 million rows, on a laptop that was busy with other work too. Most of that is DuckDB writing the new tables, so it grows with the size of what changes |
| Can an older DuckDB still use it? | Yes. DuckDB 1.0, 1.1, 1.4 and 1.5 could read every table and view in a new production file, and load data into it between releases |
| Can a dashboard keep reading? | Not while production changes. If it keeps the file open all the time, a release can't go through |

## What it can't do yet

- Other warehouses than DuckDB files, sending alerts, and deciding who may deploy.
- While Gremlin builds and compares a release, other programs can read production but not write to it. During the attacks they get a turn after every raw table.
- Every rehearsal copies incremental tables as a whole. For very large ones that takes time and disk space.
- Undo doesn't bring back a view that already gave nothing but an error before the release.
- When the first deploy to a new database fails halfway, an empty database file can stay behind.