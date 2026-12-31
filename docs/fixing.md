# Fixing a problem

A red lamp says that something is wrong, but not why. The gremlin follows it back to where it starts. When a few more lines are enough, it has an idea itself. For everything else, you change the project, or your coding agent does. Either way, you see what a change does before it's real.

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

## What would the gremlin do?

Some problems only take a few more lines in one file. For those, the gremlin has ideas. It tries each one in a copy first, and only shows those that take the problem away and break nothing else. In the world they stand on the floor as see-through machines. Press `I` or click one to see the exact lines, and what else they change. In the terminal, `gremlin fix` prints them below the cause. In the example there are two:

```text
row    Add ST-25 to stations
       in seeds/stations.csv
       24   ST-23,Weather Tower,55.68044,12.61930,18
       25   ST-24,Beacon Park,55.70348,12.58260,14
       26 + ST-25,‹station_name›,‹latitude›,‹longitude›,‹docks›
       I can't know what else belongs in there, so you fill that in.
       This fixes it. Nothing fails any more.
         ~ stations         seed   changed      24 → 25 rows, +1 −0
         + station_balance  table  built again  25 rows
         Morning van route gets new data again

skip   Leave 51 rows out of stg_trips
       in models/staging/stg_trips.sql
        9       rider = 'member' as is_member
       10   from {{ source('operations', 'trips') }}
       11 + where end_station_id is distinct from 'ST-25'
       Rows of operations.trips that have ST-25 as end_station_id don't come in any more.
       When another wrong value arrives, the check still says so. Better when someone can fix it where the data comes from.
       This fixes it. Nothing fails any more.
       These have fewer rows than before: stg_trips (51), station_visits (102). Make sure that nobody misses them.
```

Both make every check pass, but they don't do the same. With the second one, the city dashboard misses 51 trips. Only you know which one is right, so read what else it changes before you pick one.

| What's wrong | What the gremlin can add |
| --- | --- |
| A value that a seed doesn't have | A row for it. You fill in what the gremlin can't know, such as a name (`row`) |
| A value that isn't in the list of an `accepted_values` check | That value, in the list (`value`) |
| A wrong or an empty value that was already in the raw data | A filter in the first model after it, so that those rows stay out (`skip`) |
| Rows that arrived more than once and are exactly the same | `distinct` in the first model after them (`once`) |
| An attack that no check noticed | The check that would have noticed it. **Try this check in a copy** is next to the attack |

**Put it in the file** does just that, and **Take it out again** undoes it. After that, run the factory to make it real.

In the terminal, those are `gremlin fix --use row` and `gremlin fix --undo`. It asks you what the gremlin can't know, or takes that from `--set station_name="Harbour Bath"`, once for every column. Then it tries the files as they are now, and exits the way `gremlin try` does. `--undo` takes out the last thing that went in, or with `--select stations` the last thing for that seed, model or file.

- **It only adds.** Everything else in the file stays the way it is, letter by letter. It never takes a check or a row out of a file.
- **It leaves a file alone when someone else changed it.** After an edit it doesn't put anything in that file, and doesn't take anything out any more. Undo the edit, and it can again.
- **It has no idea** when that takes more than a few lines. That's so with more than five wrong values, when a model does something wrong itself, or when rows would have to stay out of SQL with a join in it. Then it says so, and it's up to you or your coding agent.
- **It looks by itself** after you press `F`, if it expects that to take ten seconds at most. Otherwise it asks first.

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
| **This isn't it yet.** Something still fails. Or it fixes one thing, but something else still fails | 1 |
| **This breaks something** that worked | 1 |
| It couldn't try, for example because there was no run yet or nothing changed. Or the files or the raw data changed while it was busy, so the answer wouldn't be about what's there now | 2 |

### Green isn't always right

You can also make the check in the example pass by leaving out those 51 trips. Then nothing fails either, but the dashboards miss them. So Gremlin always says it when tables have fewer rows than before, and how many. If you add a value to the list of an `accepted_values` check, it says that as well: maybe that value is right, and maybe it isn't. Only you know. And when a check isn't the same any more, and Gremlin can't tell whether it still finds as much, it asks you to make sure.

### Good to know

- **It stays a try.** The workshop, your own databases and production stay the way they are. Run the factory to build it there, and [release it](deploying.md) for production. A try is thrown away when you run the factory, try something else or close Gremlin, and after an hour.
- **Incremental tables keep the rows they have,** as in a normal run, so only new rows are different. `gremlin try --full-refresh`, or **Try with incremental tables from scratch**, shows what happens when they start over. In the example, leaving out those 51 trips takes two bikes off the list for a service, but only then. If you like what you see, **Run the factory** in that panel does the same for real, unless the files have changed since.
- **Only your change counts.** If the raw data changed since the last run too, Gremlin builds the old files again as well, from the same data. That takes the files of the last run. Without those, such as right after an update from 0.1.0, it says what's different but not that your change did it. Columns that are different every time, for example because of `now()` or `random()`, are left out. It says which ones.
- **A name is a change too.** When a table gets another name in the database, or is stored in another way, it says so. Whatever reads that table outside the project may not find it any more.
- **Someone else can try it as well.** When the world is open, `gremlin try` and `gremlin fix` in a terminal use the Gremlin that has the project open. The gremlin tells you when a try is done, and `T` shows it. When it has ideas, `I` shows those. So you can watch what your agent is doing.
- **It takes as long as building what the change touches,** and sometimes two or three times that, when it also has to build the old version, or find out what changes by itself.

## What it won't do

- **Change your files by itself.** One of its own ideas only goes in when you say so, and comes out again when you say so. You do the rest, or your agent.
- **Call something a fix** when a check is gone or finds less.
- **Touch production.** A fix only gets there with a release.
- **Guess.** When it doesn't know, it says so.

## What comes next

Finding the cause, the gremlin's own ideas and trying a change all work for dbt on DuckDB. Next is all of this on Postgres, for dbt and for your own Python and SQL.
