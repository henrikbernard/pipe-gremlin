# Fixing a problem

A red lamp says that something is wrong, but not why. The gremlin follows it back to where it starts. Then you change the project, or your coding agent does, and you see what that does before it's real.

```text
find the cause  →  change the files  →  try it in a copy  →  run it
```

So far this only works for dbt projects on DuckDB, and version 0.1.0 doesn't have it yet. [What comes next](#what-comes-next) is at the end.

## Where does it start?

Press `F` at a machine with a red or yellow lamp. The gremlin runs back along the belts to where the problem starts, and takes you along. Anywhere else, `F` is about the first thing that's wrong. In the terminal, `gremlin fix` does the same, and `--select` makes it about one model or check. In the example project it says:

```text
relationships on station_visits.station_id

  51 rows in station_visits have a station_id that stations doesn't have: ST-25.
  It comes from end_station_id in operations.trips (raw/trips.csv), where 51 of the 5,248 rows have it. The first one has started_at 2026-10-18 15:36:29.
  seeds/stations.csv has no row for it. So either a row is missing there, or operations.trips (raw/trips.csv) is wrong.

The way back
  station_visits.station_id        51 of 10,496 rows
  stg_trips.end_station_id         51 of 5,248 rows
  operations.trips.end_station_id  51 of 5,248 rows
```

It takes the rows that the check found, and looks for them in the tables that they were made from, one machine back at a time. The SQL says which column a value can come from, and the rows say whether it really does. When there are more than 100,000 of them, it takes 100,000 from everywhere. It says so then, and also which numbers are only about those.

| What's wrong | What it finds out |
| --- | --- |
| A value that isn't in another table, or not in a list | Where it comes from, and whether that other table never had it, or a model left it out |
| An empty value | Whether it was empty from the start, or which join found nothing |
| Rows that are there twice | Whether they arrived that way, or which model made them double |
| A check of your own | The same for the rows that your query finds, as long as they can be found in a table |
| A model that can't be built | What the error is about, and which view it really goes wrong in |

When it blames a model, it runs the SQL of that model again, to see whether the same rows really come out like that. And when rows in another table may be why, it can run that SQL as if those weren't there, or only once, to see whether the problem goes away. It only says that a problem starts somewhere when that's so for at least nine of every ten rows.

When it can't follow something any further, it says so and stops there. It never guesses. It's always about the last run. If someone changed files since then, or the raw data is different now, it says that too.

## Let your coding agent fix it

The panel has a task that you can paste into Claude Code, Codex or another agent. `gremlin fix --task` prints it. It says what's wrong, where that starts, and which files to look at. It also says what the agent shouldn't do: remove or weaken a check, change the raw data, make something up, or run anything for real.

There are no rows in it. The values that are wrong are, such as `ST-25` here, so read it before you paste it.

There's no AI in Gremlin itself. So this works with any agent, needs no key, and Gremlin still sends nothing to anyone.

## Try a change

Save a change and press `T`, or run `gremlin try`. Gremlin builds whatever the change touches in a database next to the workshop, checks it, and compares it with the last run. After adding the station that's missing in the example, it says:

```text
Checks
! not_null on stg_bikes.last_serviced_on      still finds 3 bad rows, but only warns
✓ relationships on station_visits.station_id  found 51 bad rows, and now it's fine
✓ unique on station_balance.station_id        couldn't look, and now it's fine

Tables
~ stations         seed   changed      24 → 25 rows, +1 −0
+ station_balance  table  built again  25 rows
  7 more stay the same.

Outside the project
  Morning van route gets new data again

16 checks pass, 0 fail, 1 only warns.
This fixes it. Nothing fails any more.
```

In the world, you can also walk through the factory as it is after the change, and look at the rows that are different.

| What it can say | `gremlin try` exits with |
| --- | --- |
| **This changes nothing.** Every table and every check stays the same | 0 |
| **Nothing fails, just like before** | 0 |
| **This fixes it.** Something failed, and nothing does any more | 0 |
| **Nothing fails, but** a check is gone, only warns now, or looks for less than before. That's not a fix | 1 |
| **This isn't it yet.** Something still fails | 1 |
| **This breaks something** that worked | 1 |
| It couldn't try, for example because there was no run yet or nothing changed. Or the files or the raw data changed while it was busy, so the answer wouldn't be about what's there now | 2 |

### Green isn't always right

You can also make the check in the example pass by leaving out those 51 trips. Then nothing fails either, but the dashboards miss them. So Gremlin always says it when tables have fewer rows than before, and how many. If you add a value to the list of an `accepted_values` check, it says that as well: maybe that value is right, and maybe it isn't. Only you know. And when a check isn't the same any more, and Gremlin can't tell whether it still finds as much, it asks you to make sure.

### Good to know

- **It stays a try.** The workshop, your own databases and production stay the way they are. Run the factory to build it there, and [release it](deploying.md) for production. A try is thrown away when you run the factory, try something else or close Gremlin, and after an hour.
- **Incremental tables keep the rows they have,** as in a normal run, so only new rows are different. `gremlin try --full-refresh`, or **Try with incremental tables from scratch**, shows what happens when they start over. In the example, leaving out those 51 trips takes two bikes off the list for a service, but only then. If you like what you see, **Run the factory** in that panel does the same for real, unless the files have changed since.
- **Only your change counts.** If the raw data changed since the last run too, Gremlin builds the old files again as well, from the same data. That takes the files of the last run. Without those, such as right after an update from 0.1.0, it says what's different but not that your change did it. Columns that are different every time, for example because of `now()` or `random()`, are left out. It says which ones.
- **A name is a change too.** When a table gets another name in the database, or is stored in another way, it says so. Whatever reads that table outside the project may not find it any more.
- **Someone else can try it as well.** When the world is open, `gremlin try` and `gremlin fix` in a terminal use the Gremlin that has the project open. The gremlin tells you when a try is done, and `T` shows it. So you can watch what your agent is doing.
- **It takes as long as building what the change touches,** and sometimes two or three times that, when it also has to build the old version, or find out what changes by itself.

## What it won't do

- **Change your files.** You do that, or your agent.
- **Call something a fix** when a check is gone or finds less.
- **Touch production.** A fix only gets there with a release.
- **Guess.** When it doesn't know, it says so.

## What comes next

1. **Finding the cause and trying a change,** for dbt on DuckDB. This works.
2. **Ideas from the gremlin itself,** for when adding a few lines is enough: a row that's missing in a seed, a new value in a list, double rows, or a check that would have noticed something. It tries each idea in a copy first, and shows it as a see-through machine with the results next to it. You see the exact lines. One click puts them in your file and another takes them out again, but not when you edited that file in the meantime.
3. **All of this on Postgres,** for dbt and for your own Python and SQL.
