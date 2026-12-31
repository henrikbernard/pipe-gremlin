# Changes

## Not released yet

For dbt projects on DuckDB, Gremlin now helps you to fix things:

- Press `F` at a red lamp, or run `gremlin fix`, to see where a problem starts: in which table, which column and which rows. It also writes a task for your coding agent.
- Press `I` to see what the gremlin would do about it, when that only takes a few more lines: a row that's missing in a seed, a value for a list, or a filter for rows that shouldn't be there. It tries every idea in a copy first, and shows what else it changes. One click puts the lines in your file, and another takes them out again. `gremlin fix` does the same in the terminal.
- After an attack that nobody noticed, you can try the check that it suggests, and put that in your project with one click.
- Press `T`, or run `gremlin try`, to see what a change does to your checks, your tables and the dashboards behind them, before you run it for real.
- When you undo a change in your files, the lamps go back to what the last run said. And a seed only counts as changed when there's something else in it.

[Fixing a problem](https://github.com/henrikbernard/pipe-gremlin/blob/main/docs/fixing.md) says how.

Fixed:

- A `.yml` file with a list between brackets could be an error, although dbt reads it: when the last bracket is right below the name of the list.
- After walking from one raw table to the next, a click on **Break a copy** could still break a copy of the first one. **Details**, after watching two attacks, could show the first one too.
- When a link to a database led to another file halfway through a rehearsal, that rehearsal could wait forever.
- When you went back to the workshop while a rehearsal was only just starting, it still took you to the release a moment later.

## 0.1.0

The first version that you can download.

- Walk around inside your own pipeline: a dbt project on DuckDB or Postgres, or your own scripts and SQL on Postgres.
- Run it, and see which checks fail and what waits for them.
- Let the gremlin break copies of your raw data, and find the mistakes that none of your checks notice.
- See what a release would change in production, release it, and undo it.
- `gremlin example` makes a small project with a mistake in its data, to try all of that on.

It's for Linux with glibc 2.28 or newer and for macOS 11 or newer, with an x86-64 or ARM64 processor.

Not everything that dbt can do works on DuckDB yet: packages, snapshots, Python models, hooks and unit tests don't. On Postgres your own dbt does the work, so there they do.
