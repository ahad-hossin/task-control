# Task Control

A light Windows 11 task manager with permanent history, written in Rust.

**Status:** 0.2.0 speaks English, German and Spanish and can update itself. A real update from one published
version to the next has not been tried yet.

## What it does

- Show CPU, memory, disk, GPU, network, temperature and power use, live and at any past moment
- Name the apps behind a slowdown, and record events such as crashes and new startup items
- Kill, suspend, disable, prioritize or block network access for an app
- Estimate electricity use and cost per app
- Replace Windows Task Manager, if you choose to

It makes no network requests unless you let it look for updates; the setup asks. History stays on your PC.

You can also look once with "Check now", in Settings or in About, which leaves the daily look off. Only a
version signed with one of the two keys of this project is installed.

## Targets

| | Budget |
|---|---|
| Memory in the tray | under 15 MB |
| Memory with the window open | under 40 MB |
| CPU | under 0.5% |
| Program file | under 7 MB |

## Documents

- [Design spec](docs/superpowers/specs/2026-12-26-task-control-design.md)
- [UI notes](docs/ui-notes.md)

## Development

Work happens on short-lived branches and reaches `main` through pull requests. Commit messages follow
[Conventional Commits](https://www.conventionalcommits.org/). Each milestone is one phase of the design.

## Credits

Icons: [Solar](https://www.figma.com/community/file/1166831539721848736) by 480 Design,
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
