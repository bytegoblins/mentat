# mentat documentation

This directory is an [mdBook](https://rust-lang.github.io/mdBook/) for the
embedded mentat store: getting started, architecture, the Datalog language,
the pull API, time travel, schema and scripting.

Build it:

```sh
mdbook build docs      # output in docs/book/
mdbook serve docs      # live preview
```

Kept alongside the book (not part of it): design notes and plans
(`design/`, `superpowers/`, `*-plan.md`, `turso-backend.md`,
`datalog-planner.md`), a walkthrough of the new Datalog engine
(`datalog-walkthrough.md`; its language on one page is `../crates/datalog/SYNTAX.md`) and the research for it (`research_notes/`, `reports/`), benchmark write-ups (`benchmarks/`),
`RESUME-CHECKPOINT.md`, `crates-io-publishing.md` and `CONTRIBUTING.md`. Some of these describe the PostgreSQL and DuckDB backends,
which were removed in December 2026; they are history.
