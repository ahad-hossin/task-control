# Task Control

A light Windows 11 task manager with permanent history, written in Rust.

**Status:** in build. Phase 1 is on `main`; phases 2 to 5 are being built. There is no release yet.

## What it will do

- Show CPU, memory, disk, GPU, network, temperature and power use, live and at any past moment
- Name the apps behind a slowdown, and record events such as crashes and new startup items
- Kill, suspend, disable, prioritize or block network access for an app
- Estimate electricity use and cost per app
- Replace Windows Task Manager, if you choose to

It makes no network requests unless you turn on updates. History stays on your PC.

Updates are not available until the first release.

## Targets

| | Budget |
|---|---|
| Memory in the tray | under 15 MB |
| Memory with the window open | under 40 MB |
| CPU | under 0.5% |

## Documents

- [Design spec](docs/superpowers/specs/2026-12-26-task-control-design.md)
- [UI notes](docs/ui-notes.md)

## Development

Work happens on short-lived branches and reaches `main` through pull requests. Commit messages follow
[Conventional Commits](https://www.conventionalcommits.org/). Each milestone is one phase of the design.

## Credits

Icons: [Solar](https://www.figma.com/community/file/1166831539721848736) by 480 Design,
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
