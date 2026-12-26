# Changelog fragments

One file per change, named `<pr-number>-<slug>.md`. The dashboard splices every fragment into the
`## [Unreleased]` section of `CHANGELOG.md` at serve time, newest first, so two pull requests never
edit the same lines.

## How to write one

Start with a `###` heading that names the change, then a few bullets on what a user would notice.
This README is not an entry and is never rendered.
