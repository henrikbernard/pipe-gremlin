# Harbour Bikes

A small dbt project for trying Pipe Gremlin: two months of made-up bike trips. `gremlin example` makes
a copy of it and opens that. To open it again later, run this in its folder:

```bash
gremlin open
```

## Something is wrong, on purpose

Press `R` to run the factory. `station_visits` breaks, because bikes were returned to a station
that isn't in `seeds/stations.csv`. Everything after it waits, so the van crew never gets a route
based on missing data.

Press `F`, and the gremlin takes you to the trips where that starts.

To fix it, leave the world open and add the missing station to the end of `seeds/stations.csv`:

```csv
ST-25,Lighthouse Pier,55.70120,12.60510,18
```

The factory notices as soon as you save. Press `T` to see what your change does, and `R` to run it
for real.

`stg_bikes` also has a warning: three bikes have never been serviced. Warnings don't stop anything.

## What nobody would notice

Once the factory runs, walk to `operations.trips` and press `X`. The gremlin breaks copies of the
trips and shows which mistakes would reach the city dashboard without a single check going off, such
as trips without an end time.

## Take it to production

Press `L` to go to the launch pad, and rehearse a release for `prod`. That's a second database in
`profiles.yml`, which doesn't exist until you launch. As long as the mistake is there, nothing gets
through. After the fix, type `prod` and off it goes.

Then change a model, such as `models/marts/daily_trips.sql`, and rehearse again: now you see which
rows would change. If you launch it and don't like it, undo it.

It's an ordinary dbt project, so `dbt build` works here too, with the
[dbt-duckdb](https://github.com/duckdb/dbt-duckdb) adapter.
