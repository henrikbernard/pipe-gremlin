# Harbour Café

A small pipeline without dbt, for trying Pipe Gremlin: Python copies the sales of a café from its tills
into Postgres, SQL files clean them up, and views in `marts` show the result. The layers are called
bronze, silver and marts.

The tills are on a SQL Server. So that you don't need one, `cafe/tills.py` stands in for it with made-up
data that's the same every time.

## Try it

You need Postgres 15 or newer. One in Docker will do, and only this computer can reach it:

```bash
docker run -d --name gremlin-postgres -e POSTGRES_PASSWORD=gremlin -p 127.0.0.1:5432:5432 postgres:17
```

Then, in this folder:

```bash
python3 -m venv .venv && . .venv/bin/activate && pip install -r requirements.txt
cp .env.example .env
gremlin open .
```

Press `R` to run the factory. At first you only see the steps from `gremlin.yml`. Once they've run, Gremlin
knows what they made, and every table and view gets a machine.

## Something is wrong, on purpose

`silver.sales` has a warning: 12 sales were paid with a customer card that doesn't exist any more. It's only
a warning, so the marts are still made. Go there and press `E` to see which ones.

## Things to try

- Change a query in `sql/silver` or `sql/marts` and save it. The machines that it makes say that they've
  changed. Press `R` again.
- Make a mistake in one, such as a column that doesn't exist, and run it. Everything after it waits, and
  the machine shows what the step said.
- Go to the pump called SQL Server and load the data again.
- Walk to `bronze.products`, press `X` and let the gremlin loose. A price that's 100 times too high ends up in both
  marts and nothing notices. The gremlin has a check for that. A category that nobody knows is noticed too late: the
  marts are views, so it's already in there when the check on `silver.products` goes off. The gremlin's check for
  that one looks at `bronze.products`, so it's in time. Add it to `gremlin.yml`, press `R` and try again.
- Take `WHERE s.voided = 0` out of `sql/silver/3_sales.sql`. Everything stays green, and the café suddenly
  sells more. Which check would have noticed?

## Take it to production

Make an empty database to play production, and tell Gremlin about it in `.env`:

```bash
docker exec gremlin-postgres createdb -U postgres cafe
echo 'PROD_DB=postgresql://postgres:gremlin@localhost:5432/cafe' >> .env
```

Press `L` for the launch pad and rehearse a release for prod. Look at what would change, type `prod` and launch it.
Then change a query, release that as well, and undo it. `gremlin refresh --target prod` is what a scheduler would run
every night.

Done? `docker rm -f gremlin-postgres` throws that Postgres away, with everything in it.

[A pipeline of your own code](../../docs/custom-code.md) says how to do this with your own.
