# Arteliq

Arteliq runs a local team of coding agents. Start with a goal and follow the plan, task board, workers, review and final audit in your browser. The command line and dashboard use the same project data.

## Installation

```sh
pip install arteliq==0.2.0
arteliq --version
arteliq providers
arteliq app
```

This wheel installs two native commands, `arteliq` and `artel`. There is no Python module to import. To install without a Python environment, download an executable from [GitHub Releases](https://github.com/MisterReds/arteliq/releases/tag/v0.2.0).

A live project requires an available Codex or Claude Code client, or a configured model API. To try the workflow without a subscription or API calls, use the scripted example.

```sh
arteliq run "Create and verify a short report" --provider scripted
arteliq status
```

The scripted example exercises the workflow with a fixed demonstration task. The dashboard is compiled from Rust to WebAssembly and served from the executable. The browser and project-specific tools are separate programs.

[Documentation in Russian](https://github.com/MisterReds/arteliq#readme) · [Release notes](https://github.com/MisterReds/arteliq/blob/v0.2.0/docs/0.2.0-release.md)
