<p align="center"><img src="https://raw.githubusercontent.com/MisterReds/arteliq/master/docs/brand/arteliq-logo.svg" alt="Arteliq" height="72"></p>

**Arteliq** turns a goal into a task graph, schedules workers, runs acceptance checks and records review decisions. Open the local dashboard to inspect the board, see tool calls and resume paused work.

**Arteliq** превращает цель в план с зависимостями, запускает исполнителей и проверяет результат. В панели видны задачи, вызовы инструментов и решения ревьюера.

<p align="center"><img src="https://raw.githubusercontent.com/MisterReds/arteliq/master/docs/img/app-project-light.webp" alt="Arteliq dashboard: project page" width="760"></p>

## Getting started

Use Python 3.10 or newer in a virtual environment.

```bash
python -m pip install arteliq
arteliq --version
arteliq providers
arteliq app
```

Connect a supported runtime (Codex, Claude Code, an API or a local provider) before assigning a real project. For an offline installation check, use the scripted provider.

```bash
arteliq run "Write a short guide to SQLite WAL mode" --provider scripted
arteliq status
```

## Version 0.2.0

- Missing review decisions pause work for recovery. In Git worktrees, only the reviewed revision can be accepted.
- Codex usage separates cached reads and flags incomplete measurements. Token admission is checked between calls. In-flight calls can exceed the threshold.
- Adaptive routing is opt-in. To require a final goal audit even for small clean runs, set `roles.skip_on_easy` to `false`.
- PyPI distributes the Python CLI and dashboard. The [Linux build](https://github.com/MisterReds/arteliq/releases/tag/v0.2.0) adds a Rust launcher, local HTTP server and loop detector. Both use Python for orchestration.

[Documentation in Russian](https://github.com/MisterReds/arteliq#readme) · [Release notes](https://github.com/MisterReds/arteliq/blob/v0.2.0/docs/0.2.0-release.md)
