# Pipe Gremlin

Your data pipeline becomes a factory. Raw tables are mines, models are machines, checks are gates, and the belts carry as much as your tables really hold. It works with dbt projects on DuckDB and [on Postgres](docs/postgres.md#dbt-on-postgres), with [your own scripts on Postgres](#without-dbt), and with [both in one pipeline](docs/custom-code.md#dbt-as-one-of-the-steps). You walk through it with a gremlin that leads you to whatever is broken. When it works, you send it to production from the launch pad.

![A dbt project as a factory. The gremlin stands next to a table with a red lamp. It says that 51 of its rows have a station_id that matches nothing, and that it can show you where that starts.](docs/world.webp)

## Install it

On Linux or a Mac:

```bash
curl -fsSL https://github.com/henrikbernard/pipe-gremlin/releases/latest/download/install.sh | sh
```

That puts one program in `~/.local/bin` and changes nothing else. Run it again for a newer version.

```bash
gremlin example      # a small project with a mistake in its data, for you to find and fix
gremlin open <path>  # your own project
```

It needs Linux with glibc 2.28 or newer, such as Debian 10, Ubuntu 20.04 or RHEL 8, or macOS 11 or newer. The processor has to be x86-64 or ARM64. There's no version for Windows or Alpine yet.

Before a version comes out, GitHub installs it and tries it on AlmaLinux 8, Debian 12, Ubuntu 24.04, Fedora, Arch Linux, macOS 15 and macOS 26. It should work on macOS 11 to 14 as well, but nobody has tried that yet.

You can also get a file from [the releases](https://github.com/henrikbernard/pipe-gremlin/releases), [check it](SECURITY.md#the-downloads) and put the program in there wherever you like. If a browser got it on a Mac, run `xattr -d com.apple.quarantine gremlin` once, because it isn't signed by Apple. Or [build it yourself](CONTRIBUTING.md#build-it-yourself).

## Walk around

| Key | |
| --- | --- |
| `W` `A` `S` `D` or arrows | Walk. Hold `Shift` to run |
| Mouse | Drag to turn, scroll to zoom, and click a machine to look inside |
| `E` | Look inside the machine next to you: rows, checks, code and columns |
| `R` | Run the factory, or stop it |
| `G` | Ask the gremlin for the next problem |
| `F` | Let the gremlin show you where a problem starts |
| `I` | Look at what the gremlin would do about it |
| `T` | Try what you changed, before you run it for real |
| `X` | At raw data: let the gremlin break a copy, or see what got through. With [your own code](#without-dbt), it first shows you what it can do |
| `L` | Go to the launch pad: see what would change in production, release it, or undo a release |
| `/` | Find a machine and travel to it |

Keep your own editor open next to it. The factory follows every file you save.

`gremlin run <path>` builds and checks a project without the world, and exits with 1 when something fails.

## Fixing what's broken

Press `F` at a machine with a red lamp. The gremlin runs back along the belts to where the problem starts, and shows you the rows that it's about.

When a few more lines are enough, it has an idea itself: a row that's missing in a seed, a value for a list, or a filter for rows that shouldn't be there. It tries that in a copy first, and puts it on the floor as a see-through machine. Press `I` to see the exact lines and what they change. One click puts them in your file, and another takes them out again.

For everything else, fix it yourself, or paste the task that the gremlin writes for you into Claude Code, Codex or another coding agent. There's no AI in Gremlin itself. Then press `T`. Gremlin builds your change in a copy, and shows what it does to your checks, your tables and the dashboards behind them. A check that you removed or weakened doesn't count as a fix. In the terminal it's `gremlin fix` and `gremlin try`, so your agent can see for itself whether its change works.

[Fixing a problem](docs/fixing.md) says how. So far this only works for dbt projects on DuckDB. Version 0.1.0 doesn't have it yet, so until the next one you have to [build Gremlin yourself](CONTRIBUTING.md#build-it-yourself) for it.

## What the gremlin is for

A green check only tells you that today's data is fine. Would you notice if tomorrow's isn't? Walk up to a raw table and press `X`. The gremlin breaks a copy of it: rows that arrive twice or not at all, columns that disappear, empty values, numbers that are 100 times too big. After each attack it rebuilds everything that comes after the table and compares the result with an undamaged run.

| Result | |
| --- | --- |
| Nobody noticed | Broken data reached the end of the line and no check went off |
| Noticed too late | A check went off, but a table, view or dashboard at the end already had the broken data |
| Caught | A check, or a build or step that failed, kept it away from the end of the line |
| Harmless | Nothing at the end of the line changed |
| Not clear | Nobody can tell, for example because it got to something that the gremlin can't see into. It says why |

The end of the line is everything that nothing else is made from. People may look at something before that as well, so the gremlin also says how far it got.

Open an attack to see the broken rows, what changed because of them and, where Gremlin has one, a check for your project. Every check it suggests was tried on both versions: it's quiet on your real data and goes off on the broken copy. **Show on the map** lets you follow the broken data through the factory.

dbt's incremental tables are built from scratch for every attack. In real life they keep the rows they already have, so there an attack can do less, or stay longer.

After you change a table, run the factory again before you attack it. The results are gone when you close Gremlin. `gremlin attack <path>` does the same in the terminal after a `gremlin run`, for every raw table that something is made from, or for one with `--select <name>`. With `--minutes <number>` it starts no new attacks after that time. It exits with 1 when something went unnoticed, and also when it can't tell: when a result isn't clear, when a table couldn't be tried or no attack on it changed anything, or when there was no time for any attack.

## Taking it to production

`dbt build` changes production while it's still checking. Gremlin builds and checks everything next to production first and shows you what would change, down to the rows. Then it replaces all tables at once. Do it at the launch pad, or in the terminal:

| Command | |
| --- | --- |
| `gremlin deploy --target prod` | Shows what would change, and releases it when you type the name of the target. With `--dry-run` it only shows it |
| `gremlin undo --target prod` | Puts back what was there before the last release |
| `gremlin refresh --target prod` | Builds production again from today's raw data, with the version that's live. For cron: it asks nothing, and changes nothing when a check fails |
| `gremlin releases --target prod` | Lists everything that was released |

With dbt, `prod` is an output in your `profiles.yml`: a DuckDB file, or a database on Postgres. With [your own code](docs/custom-code.md#releases), it's one of the `targets` in `gremlin.yml`. [Deploying to production](docs/deploying.md) says what stops a release, how far you can go back, and what Gremlin can't do yet. On Postgres, [some of that is different](docs/postgres.md#releases).

## Without dbt

Is your pipeline a pile of Python and SQL that fills tables in Postgres (15 or newer)? Describe its steps in a small file called `gremlin.yml`. Gremlin then runs your own commands in a database that it can throw away, and asks Postgres what every step read and wrote. That's how it knows which machines there are and which belts go where. You don't have to change your code, as long as it gets its connection from a setting. Do your scripts load the raw data, and does dbt do the rest? Then your dbt project is [one of the steps](docs/custom-code.md#dbt-as-one-of-the-steps).

[A pipeline of your own code](docs/custom-code.md) says how. [Harbour Café](examples/harbour-cafe/README.md) is an example, from SQL Server by way of bronze and silver to views in `marts`. The gremlin attacks these pipelines as well: [this is how](docs/custom-code.md#attacks). And it goes to production from the same launch pad: [releases of your own code](docs/custom-code.md#releases).

## What happens to your data

This is about dbt projects by themselves. For your own code, with or without dbt, [it's in the guide](docs/custom-code.md#your-databases-stay-the-way-they-are).

With DuckDB, Gremlin runs your project itself and builds in its own database, `.gremlin/workshop.duckdb` in the project folder. With Postgres, it starts your own dbt in a database that it made on the server in `GREMLIN_DB`, and copies the raw tables that your project uses there, in a transaction that can't write. It opens the databases in your `profiles.yml` read-only, and only while it needs them. `dbt build` keeps working on the same project. The gremlin's attacks happen in copies next to that database, and those are deleted afterwards. The same goes for a change that you try, for the gremlin's own ideas, and for a rehearsal, which starts with a copy of what production has. It only writes in the files of your project when you put one of those ideas in there, or take it out again.

Only a release that you confirm, an undo or a refresh changes production. That also gives it a small extra schema, `gremlin`, with the list of releases. On Postgres, what an undo needs is in production too, in schemas such as `gremlin_7`.

## What it understands of dbt

Models (view, table, incremental with `append`, `delete+insert` or a plain `merge`, ephemeral), seeds, sources, exposures, your own macros, variables, and generic and singular tests with `where` and `severity`. It says so when a project uses something it can't run yet: dbt packages, snapshots, Python models, hooks, unit tests, some incremental settings, or a warehouse other than DuckDB or Postgres. On Postgres your own dbt does the work, so there you can use everything that `dbt-postgres` can do. Where dbt refuses something, so does Gremlin: a green factory should also be green in production.

## What it looks like is code, too

Scripts for Blender make all the machines, plants and people. You don't need Blender to use or build Gremlin, only to change them. [The models in the world](docs/models.md) says how.
