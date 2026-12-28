# Changes

## 0.1.0

The first version that you can download.

- Walk around inside your own pipeline: a dbt project on DuckDB or Postgres, or your own scripts and SQL on Postgres.
- Run it, and see which checks fail and what waits for them.
- Let the gremlin break copies of your raw data, and find the mistakes that none of your checks notice.
- See what a release would change in production, release it, and undo it.
- `gremlin example` makes a small project with a mistake in its data, to try all of that on.

It's for Linux with glibc 2.28 or newer and for macOS 11 or newer, with an x86-64 or ARM64 processor.

Not everything that dbt can do works on DuckDB yet: packages, snapshots, Python models, hooks and unit tests don't. On Postgres your own dbt does the work, so there they do.
