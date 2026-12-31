# Custom code on Postgres: the plan

It's about pipelines without dbt. For example: a Python script copies tables from SQL Server to Postgres, SQL files turn those into cleaner layers (bronze, silver), and views in `marts` serve the result. dbt on Postgres came after that, and uses most of the same work. All of it is built:

| | |
| --- | --- |
| 1. **Build:** `gremlin.yml`, running the steps, checks, and the world | Works. [A pipeline of your own code](custom-code.md) says how |
| 2. **Attack** | Works. [The same guide](custom-code.md#attacks) says how |
| 3. **Release,** undo and the daily refresh | Works. [The same guide](custom-code.md#releases) says how |
| 4. **dbt on Postgres,** with packages such as `dbt_utils` | Works, by itself and [between your own steps](custom-code.md#dbt-as-one-of-the-steps). [dbt on Postgres](#dbt-on-postgres) says how |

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

**Building, checks, the world, attacks and [releases](#releases) work,** also when dbt is [one of the steps in `gremlin.yml`](custom-code.md#dbt-as-one-of-the-steps).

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
5. **Attacks.** Gremlin breaks a source in a copy of the database, and dbt builds everything after it. When a test fails, dbt skips what comes after it, as it does in real life. [More about attacks](#attacks)
6. **Releases.** Every output in `profiles.yml` with `type: postgres` can be a target. The rehearsal starts with a copy of production's sources and of everything that dbt made there. After that it's all the same as with your own code. `dbt build` throws away the views that other people made on your tables, and a release keeps them. [More about releases](#releases)
7. **Every day,** the scheduler starts `gremlin refresh --target prod` instead of `dbt build`. The version that it keeps has `dbt_packages` in it, although git doesn't. When dbt itself has another version by then, Gremlin says so.
8. **Your own steps and dbt together.** Often a script loads the raw data and dbt does the rest. For that, a step in `gremlin.yml` can say `dbt: .` instead of `run`, with the folder of the dbt project. Then the other steps bring in the raw data, and everything works in the same database. [The guide for your own code](custom-code.md#dbt-as-one-of-the-steps) says how.

### What's different from the first plan

That plan built in schemas of its own on your dev server. This one makes databases of its own, as with your own code. dbt doesn't always put its own schema in front: many projects have a macro (`generate_schema_name`) that leaves it out, mostly for production. Then a rehearsal would end up in the real tables. The price is that the raw data has to be copied, so that takes time and room.

### What it won't do

- **dbt 2.** Its documentation doesn't list Postgres yet. It writes the same `manifest.json`, so it can probably be added later. Until then, Gremlin says that it needs dbt 1.
- **The dbt command of the dbt platform.** That's also called `dbt`, but it works with the connection that's set over there, not with the one that Gremlin gives it. So Gremlin asks which dbt it is before it does anything, and stops if it's that one.
- **Sources with a fixed `database`.** In Gremlin's database, that name is wrong, and Postgres refuses it. Gremlin says which source it is, and that `{{ target.dbname }}` works everywhere.
- **Finding the cause and trying a change.** `F`, `I`, `T`, `gremlin fix` and `gremlin try` only work for dbt projects on DuckDB so far. Postgres [comes later](fixing.md#what-comes-next).
- **Projects on DuckDB** stay the way they are. Running those with your own dbt could give them packages and snapshots as well. That's a choice for later.

### In this order

1. Build, checks and the world. **Done.**
2. Attacks. **Done.**
3. Releases, undo and the daily refresh. **Done.**
4. A step with `dbt: .` in `gremlin.yml`. **Done.**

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

The attacks were tried on a made-up project with 16 machines, among them an incremental table, a snapshot, a materialized view and a model that uses `dbt_utils`. 60 attacks took just under three minutes. The ones on two of its raw tables were also tried with dbt 1.8, 1.9 and 1.10, and gave the same results. In a project with a thousand models after one raw table, every attack took about 33 seconds, as long as dbt alone needs for that.

The releases were tried on two made-up projects, with production on Postgres 17 and the rehearsals on 17 and 16:

- One with 10 tables and views, a role that owns them, `dbt_utils`, hooks, an incremental table, a snapshot and rights for others. A deploy or a refresh took about 7 seconds, and 75 with 27 attacks. After a deploy, two refreshes and three undos, production was exactly what it was before.
- One with everything that's less common: raw data in partitions, in a foreign table, in a view and in a materialized view, keys and checks between models, a materialized view, an unlogged table, a function from a hook and a name with a capital and a space. That one went to production and back from the launch pad too.

The tests of the releases also passed with dbt 1.8 and 1.10.

dbt as one of the steps was tried on a made-up bakery: Python loads what the tills sold, dbt has six models, a seed and a snapshot, and Python makes a report of the result. A whole run took 2.4 seconds, and 48 attacks took about a minute and a half. It went to production, was refreshed and came back, once with dbt in a folder of its own and once with everything in the same folder and `profiles.yml` in the home folder. Python's report came right every time.

### Trying it

```bash
export GREMLIN_DB=postgresql://me:secret@localhost/postgres   # where Gremlin may make databases
gremlin run <folder>                                          # or: gremlin open <folder>
gremlin attack <folder>                                       # after a run
gremlin deploy --target prod --dry-run <folder>               # shows what a release would change
```

- Gremlin uses the `dbt` on your `PATH`. `GREMLIN_DBT` can point to another one, such as the one in a virtual environment. It has to be dbt 1.8 or newer, with `dbt-postgres`.
- `GREMLIN_DB` can also be in `.env` in the project folder, together with the settings that your project and `profiles.yml` ask for. The ones that `profiles.yml` takes a host or a password from, for this project or another one, are only for Gremlin: in your models and macros, they lead nowhere. If your project asks for one of those, the rehearsal of a release says so. `GREMLIN_DBT` only counts in the terminal: dbt starts as soon as you open a project, so the project can't decide which program that is.
- If you use packages, run `dbt deps` yourself first. Gremlin doesn't download anything.
- `--load` brings in the raw data again, all of it at the same moment, so it fits together. That also happens when you load a single table. `--full-refresh` does what it does with dbt. A seed needs it when its file has other columns, for example.
- A raw table that no model and no check uses isn't copied. Gremlin says which ones those are.
- A test that isn't about any table gets a machine of its own.

### Attacks

Press `X` at a raw table, or use `gremlin attack`. [The README](../README.md#what-the-gremlin-is-for) says what the gremlin does and what the results mean. This is what's different on Postgres:

- **dbt decides how far broken data gets.** When a test fails, dbt doesn't build what comes after it, so those tables stay the way they were. A test on a source is in time for all of them. Only views that show the source without a table in between have the broken rows right away.
- **Views can also disappear.** When dbt builds a table or a view again, Postgres throws away the views on it, also the materialized ones. dbt makes those again later. If a test stops it in between, they're gone, and people only get an error. The same happens when a raw table loses a column that a view shows. The gremlin calls that "noticed too late". A table would have kept its rows.
- **Only sources get broken,** not seeds. On DuckDB, the gremlin breaks those as well.
- **A hook can do anything with a source,** and dbt doesn't say what. The same goes for a macro that looks something up in a raw table while dbt works, such as with `run_query`. When nothing else shows a source, the gremlin leaves it out. When something else does, it says that an attack can do more than you see.
- **Foreign keys count.** When your raw tables point at each other, they do that in Gremlin's database too, unless some of their rows are already wrong. So Postgres refuses an order from a customer who doesn't exist, and the gremlin says so. A foreign key on a table that dbt makes only counts when dbt builds that table again.
- **Everything has to be up to date.** If you changed a model that the gremlin works with, run the factory first. A new test counts right away. When you save a file while the gremlin is busy, it does that attack again. It only stops when your change matters for what it's doing, or when dbt can't read your project any more.
- **Incremental tables are built from scratch every time,** with `--full-refresh`. Snapshots keep the rows they have, and so does a model with `full_refresh: false`.
- **An attack takes as long as dbt needs** for everything after the raw table, and at least a few seconds. `--minutes 10` starts no new attacks after ten minutes.

### Releases

`gremlin deploy --target prod`, or the launch pad in the world (`L`), goes the same way as [with a DuckDB file](deploying.md): rehearse, attack, look, confirm, swap. The swap and the undo are the ones for [your own code](custom-code.md#releases). That guide also says what stops a release and what the login needs. This is what's different with dbt:

- **A target is an output in `profiles.yml`** with `type: postgres`. If it has a `role`, Gremlin works as that role too, so the tables belong to whoever they belonged to before.
- **The rehearsal happens in a copy of production,** on the server in `GREMLIN_DB`. It has the rows of your sources, of everything that dbt makes there, and of other tables that your code names. When dbt also turns out to read a table whose name a macro puts together, Gremlin starts over with that one.
- **What other people made on your tables stays.** `dbt build` replaces a table, and that throws away the views on it. A release leaves the table where it is and only changes the rows that differ. When the table gets another shape, such as a new column, those views are made again. Your login needs the right to do that, and Gremlin says before you confirm when it doesn't have it.
- **Your raw data can keep coming in.** New rows there don't stop a release. A change in one of dbt's own tables after the rehearsal does.
- **Hooks run in the rehearsal, not in production.** What they change there goes along: tables, views, functions, and rights on those. A hook that writes down where it is, with `current_user` or `target.host`, writes down Gremlin's server and login. One that calls another system does that in every rehearsal.
- **A hook that logs every run** changes that table every time. So every refresh is a release then, and you can only undo the last three.
- **Rights for a role that the other server doesn't have** make dbt stop there. The role only has to exist, without any rights. Gremlin gives you the command, such as `CREATE ROLE "reader"`.
- **A model that you removed** leaves its table in production, as with dbt itself. Gremlin lists those.
- **A version has everything that dbt reads,** with the packages that you installed, although git doesn't have those. It never has `profiles.yml` or `.env`. The folders in `dbt_project.yml` have to be inside the project. They can come from `env_var`, but not from anything else that dbt can fill in, such as `target.name`.
- **A refresh does the same as the last time, or it stops.** Nobody looks at it first. So when `profiles.yml`, a setting or dbt itself would now make or read other tables, run other tests, or use another folder, database, schema or role, it asks you to deploy again. It also does that when a setting that's named in your code became a password in `profiles.yml`, because dbt doesn't get to see it any more. If only the version of dbt is different, it goes on and says so. Whatever else your code asks a setting for, such as a date to start from, is what it is when the refresh starts.

**Let your scheduler start `gremlin refresh --target prod`** instead of `dbt build`, after the raw data came in. If both run, `dbt build` overwrites the release. A scheduler doesn't know where your programs are, so say that for both Gremlin and dbt. For cron:

```text
0 6 * * * cd /srv/shop && GREMLIN_DBT=/srv/shop/.venv/bin/dbt /usr/local/bin/gremlin refresh --target prod
```
