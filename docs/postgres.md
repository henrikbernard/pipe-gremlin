# Custom code on Postgres: the plan

It's about pipelines without dbt. For example: a Python script copies tables from SQL Server to Postgres, SQL files turn those into cleaner layers (bronze, silver), and views in `marts` serve the result. dbt on Postgres comes after this, and uses most of the same work.

| | |
| --- | --- |
| 1. **Build:** `gremlin.yml`, running the steps, checks, and the world | Works. [A pipeline of your own code](custom-code.md) says how |
| 2. **Attack** | Works. [The same guide](custom-code.md#attacks) says how |
| 3. **Release,** undo and the daily refresh | Works. [The same guide](custom-code.md#releases) says how |
| 4. **dbt on Postgres,** with packages such as `dbt_utils` | Building and checking works. [dbt on Postgres](#dbt-on-postgres) says how, and what's next |

## Releasing

1. **Rehearse.** Gremlin starts with a copy of production's tables and runs the new code on that. So you see what tonight's run would make, also when your code adds to tables instead of replacing them.
2. **Look and confirm.** Which tables and views change, how many rows, and who can't read something any more. You type the name of the target.
3. **Swap.** Everything changes in one transaction. If production changed since the rehearsal, it stops.
4. **Undo.** What a release replaced stays in a side schema for the last three releases, and an undo puts it back.

**The swap became a different one than in the first plan.** That plan moved every table that changed out of the way and pointed the views at the new one. Now a table that keeps its shape stays where it is, and only the rows that differ go in and out. There are three reasons for that: readers don't have to wait, views and rights of other people stay as they are, and a table of which little changes doesn't have to be kept twice. Tables that get another shape still change places, as planned.

Views that other people made on your tables keep working. If Gremlin can't do that, the release stops and says which view it is.

**The daily run has to go through Gremlin too.** If your scheduler keeps starting the old scripts, it overwrites the release the next night. So the scheduler starts `gremlin refresh --target prod` instead. That runs the version you confirmed last, checks the result, and only then swaps. If a check fails, production keeps yesterday's tables.

## What can go wrong

- **Steps that do more than fill tables,** such as sending mail or calling another system. They already do that in every run and every attack, and they would in every rehearsal. Steps with `only: release` run once, after the swap.
- **Slow steps.** The attacks in a release run all steps after the load again, every time. They stop after five minutes, and `--no-attacks` skips them.
- **Large tables.** A release copies them twice: out for the rehearsal and back in if they changed. That takes time and space. [The guide](custom-code.md#what-it-cant-do-yet) says how much.

## What was tried first

Before step 1 was built: a small pipeline of this shape in Python and SQL, with 200,000 orders and made-up data instead of SQL Server, on a throwaway Postgres 17:

| Question | Result |
| --- | --- |
| Does code with fixed schema names work in another database? | Yes, without changing it |
| Can Gremlin see what a step reads and writes? | Yes, all of it was right. What a view reads is in Postgres' own catalog |
| What does an attack cost? | Copying the 35 MB database took less than 0.2 seconds. The rest is your own steps |
| Do attacks show anything? | Empty amounts got all the way to the marts, and nothing noticed. A missing column stopped the silver step |
| Do readers notice a swap that also changes views? | No. In 1,600 reads during two swaps, each one got all old or all new data, also when a view lost a column |

Not tried yet: a real SQL Server.

## dbt on Postgres

**Building, checks and the world work. Attacks and releases aren't there yet.** The first part of [the order below](#in-this-order) is done, the other three aren't.

It's about dbt projects with `type: postgres` in `profiles.yml`. They get the same commands and the same world as every other project.

### Gremlin runs your own dbt

For DuckDB, Gremlin reads a dbt project itself and imitates what dbt does with it. On Postgres it won't. It starts the `dbt` that your terminal starts, in a database that Gremlin made, just like the steps of your own code.

| | Run your own dbt | Teach Gremlin's engine Postgres |
| --- | --- | --- |
| Is it what dbt makes? | Yes, dbt makes it | Only as far as Gremlin imitates it well |
| Packages, snapshots, hooks, unit tests, macros that ask the database | Work, because dbt runs them | Each one has to be built |
| Attacks, releases, undo | The ones for your own code | Need a version of their own |
| What you need | dbt 1 with `dbt-postgres`. Whoever has such a project has that | Nothing |
| Speed | About 2.5 seconds extra for every run and every attack | Nothing extra |

So packages such as `dbt_utils` are no step of their own any more, at least on Postgres.

### How it works

1. **One setting.** `GREMLIN_DB` leads to a Postgres where Gremlin may make databases, in the terminal or in `.env`. It's the same as `build_on` in `gremlin.yml`. Gremlin doesn't pick a server by itself, because the rows of your raw data end up there, and for a release so do production's.
2. **Reading.** `dbt parse` writes down in `manifest.json` which models, sources, tests and exposures there are and what goes into what. Those are the machines, belts and gates. Gremlin does that again after you save a file.
3. **Raw data.** dbt doesn't load that itself. Gremlin copies the tables that your project has as sources from the database of your default target, in a transaction that can't write. That happens the first time, and later with `--load`.
4. **Building.** `dbt build` runs with a `profiles.yml` from Gremlin. The name of the target and the schema are the same as in yours, so your macros do the same. Only the database is another one. While dbt works, its log says which model is running. How each one ended is in `run_results.json`. All that dbt writes down goes to a folder of Gremlin's, not to `target`.
5. **Attacks.** Gremlin breaks a source in a copy of the database, and dbt builds everything after it. When a test fails, dbt skips what comes after it, as it does in real life.
6. **Releases.** Every output in `profiles.yml` with `type: postgres` can be a target. The rehearsal starts with production's sources, snapshots and incremental tables. After that it's all the same as with your own code. `dbt build` throws away the views that other people made on your tables, and a release keeps them.
7. **Every day,** the scheduler starts `gremlin refresh --target prod` instead of `dbt build`. The version that it keeps has `dbt_packages` in it, although git doesn't. When dbt itself has another version by then, Gremlin says so.
8. **Your own steps and dbt together.** Often a script loads the raw data and dbt does the rest. For that, a step in `gremlin.yml` can say `dbt: .` instead of `run`, with the folder of the dbt project.

### What's different from the first plan

That plan built in schemas of its own on your dev server. This one makes databases of its own, as with your own code. dbt doesn't always put its own schema in front: many projects have a macro (`generate_schema_name`) that leaves it out, mostly for production. Then a rehearsal would end up in the real tables. The price is that the raw data has to be copied, so that takes time and room.

### What it won't do

- **dbt 2.** Its documentation doesn't list Postgres yet. It writes the same `manifest.json`, so it can probably be added later. Until then, Gremlin says that it needs dbt 1.
- **The dbt command of the dbt platform.** That's also called `dbt`, but it works with the connection that's set over there, not with the one that Gremlin gives it. So Gremlin asks which dbt it is before it does anything, and stops if it's that one.
- **Sources with a fixed `database`.** In Gremlin's database, that name is wrong, and Postgres refuses it. Gremlin says which source it is, and that `{{ target.dbname }}` works everywhere.
- **Projects on DuckDB** stay the way they are. Running those with your own dbt could give them packages and snapshots as well. That's a choice for later.

### In this order

1. Build, checks and the world. **Done.**
2. Attacks.
3. Releases, undo and the daily refresh.
4. A step with `dbt: .` in `gremlin.yml`.

Each one works by itself and gets its own tests. For those, `make check` needs `dbt-postgres`, and says so when it skips them.

### What was tried first

On 26 December 2026, with dbt 1.12.8:

| Question | Result |
| --- | --- |
| How long does dbt take? | A project with 60 models and 120 tests: 3 seconds to read it, 5 to 6 to build it. One table and everything after it, as in an attack: 2.6 seconds, about 2 of them to start |
| Can Gremlin give it another connection? | Yes. Its own profile won from the one in the project and from settings in the terminal, and nothing was written in the project |
| Does it say how far it is? | Yes, for every model and test when it starts and when it's done |
| Can the releases for your own code handle what dbt does on Postgres? | Yes, without changing them: tables that are replaced by renaming them, views, an incremental table and a snapshot. A deploy, a refresh and an undo all gave the right rows, and someone else's view and rights stayed |
| And if the raw data in production keeps coming in meanwhile? | That doesn't stop the release, and those tables stay out of it |
| And the attacks? | 18 attacks on 200,000 rows took 18 seconds, without dbt's own time |

The first three were tried with dbt on DuckDB. For the last three, a script did what the source code of `dbt-postgres` says that it does.

After that, the first part was built and tried with the real dbt (1.12.8, dbt-postgres 1.11.0) on Postgres 17: a small project with views, tables, an incremental table, a snapshot, hooks and every kind of test. A whole run took about 4 seconds, 1.7 of them for dbt to read the project. A second one had 400,000 raw rows, `dbt_utils`, a materialized view and a macro that leaves out the schema of the target. The six tables and views that were compared had the same rows as after `dbt build --target prod`, also with dbt 1.8.

### Trying it

```bash
export GREMLIN_DB=postgresql://me:secret@localhost/postgres   # where Gremlin may make databases
gremlin run <folder>                                          # or: gremlin open <folder>
```

- Gremlin uses the `dbt` on your `PATH`. `GREMLIN_DBT` can point to another one, such as the one in a virtual environment. It has to be dbt 1.8 or newer, with `dbt-postgres`.
- `GREMLIN_DB` can also be in `.env` in the project folder, together with the settings that your project itself asks for. `GREMLIN_DBT` only counts in the terminal: dbt starts as soon as you open a project, so the project can't decide which program that is.
- If you use packages, run `dbt deps` yourself first. Gremlin doesn't download anything.
- `--load` brings in the raw data again, all of it at the same moment, so it fits together. That also happens when you load a single table. `--full-refresh` does what it does with dbt.
- A raw table that no model and no check uses isn't copied. Gremlin says which ones those are.
- A test that isn't about any table gets a machine of its own.
