# Custom code on Postgres: the plan

It's about pipelines without dbt. For example: a Python script copies tables from SQL Server to Postgres, SQL files turn those into cleaner layers (bronze, silver), and views in `marts` serve the result. dbt on Postgres comes after this, and uses most of the same work.

| | |
| --- | --- |
| 1. **Build:** `gremlin.yml`, running the steps, checks, and the world | Works. [A pipeline of your own code](custom-code.md) says how |
| 2. **Attack** | Works. [The same guide](custom-code.md#attacks) says how |
| 3. **Release,** undo and the daily refresh | Works. [The same guide](custom-code.md#releases) says how |
| 4. **dbt on Postgres,** and then packages such as `dbt_utils` | Planned |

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

With dbt, Gremlin can build in schemas of its own on your dev server, because dbt puts the schema in front of every name itself.

The part that talks to Postgres knows nothing about dbt or `gremlin.yml`. Projects on dbt and DuckDB keep working the way they do now. Every step gets its own tests, and `make check` runs them on a throwaway Postgres.
