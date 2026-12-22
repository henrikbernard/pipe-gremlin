# Harbour Bikes

A small dbt project for trying Pipe Gremlin: two months of made-up bike trips.

```bash
gremlin open examples/harbour-bikes
```

## Something is wrong, on purpose

Press `R` to run the factory. `station_visits` breaks, because bikes were returned to a station
that isn't in `seeds/stations.csv`. Everything after it waits, so the van crew never gets a route
based on missing data.

To fix it, leave the world open and add the missing station to the end of `seeds/stations.csv`:

```csv
ST-25,Lighthouse Pier,55.70120,12.60510,18
```

The factory notices as soon as you save. Press `R` again.

`stg_bikes` also has a warning: three bikes have never been serviced. Warnings don't stop anything.

## What nobody would notice

Once the factory runs, walk to `operations.trips` and press `X`. The gremlin breaks copies of the
trips and shows which mistakes would reach the city dashboard without a single check going off, such
as trips without an end time.

It's an ordinary dbt project, so `dbt build` works here too, with the
[dbt-duckdb](https://github.com/duckdb/dbt-duckdb) adapter.
