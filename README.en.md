# Symphony CLI

> One terminal to direct all your coding agents.

[![CI](https://github.com/Vakyro/symphony-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/Vakyro/symphony-cli/actions/workflows/ci.yml)
![Status: v0.10.1](https://img.shields.io/badge/status-v0.10.1-brightgreen)
![Rust 1.95+](https://img.shields.io/badge/rust-1.95%2B-blue)
![MIT license](https://img.shields.io/badge/license-MIT-green)

[Español](README.md)

Symphony is a local runtime written in Rust that coordinates the official AI coding CLIs from a single terminal: **Claude Code, Codex, Kimi Code, Antigravity, Copilot, OpenCode, Junie and Ollama**.

![Gemini creates a file and Claude picks it up with no re-explaining](docs/assets/relevo.gif)

*Real recording; waits are sped up 6x.*

**The problem.** If you use several of these CLIs, they live in separate terminals. When one runs out of quota you open another and explain everything again. And when three agents run at once, each one starts its own builds and tests and your machine grinds to a halt.

**The idea.** Separate the **agent** from the **model**.

```text
AGENT  = task + worktree + branch + checkpoints   → kept by Symphony
MODEL  = whoever is running it right now          → replaceable
```

If Claude runs out of quota mid-task, Symphony hands the same agent to Codex, with a checkpoint built while it was working. Codex picks up from there.

> [!NOTE]
> The interface and most of the documentation are in Spanish for now.

## Install

You need Git and at least one of the supported CLIs, already signed in. Symphony is two programs, `symphony` and `symphonyd`, and both must be installed.

**Windows (PowerShell)**

```powershell
irm https://github.com/Vakyro/symphony-cli/releases/latest/download/symphony-cli-installer.ps1 | iex
irm https://github.com/Vakyro/symphony-cli/releases/latest/download/symphony-daemon-installer.ps1 | iex
```

**macOS and Linux**

```bash
curl -LsSf https://github.com/Vakyro/symphony-cli/releases/latest/download/symphony-cli-installer.sh | sh
curl -LsSf https://github.com/Vakyro/symphony-cli/releases/latest/download/symphony-daemon-installer.sh | sh
```

**From source** (Rust 1.95+)

```bash
git clone https://github.com/Vakyro/symphony-cli.git
cd symphony-cli
cargo install --path crates/cli --locked
cargo install --path crates/daemon --locked
```

To update, close Symphony, run `symphony daemon stop` in your open projects and run the same commands again.

## Use

```bash
cd your/project
symphony
```

- **Chat with any model and switch mid-conversation.** `Tab` finds a model by name. The next one receives the conversation, the `git status` and the diff.
- **Launch agents in parallel** with `/spawn <task>`. Each one works in its own worktree and branch.
- **Plan and split a big task** with `/orchester <what>`. Nothing runs until you approve the plan.
- **Message a busy agent.** If its CLI only listens between turns, the message waits and goes in next. The queue is kept on disk, so it survives closing Symphony.
- **See how much quota is left** with `symphony usage --live`: real figures for Claude, Codex, Antigravity and Copilot. Kimi, OpenCode and Junie don't report theirs, so it shows the tokens Symphony counted in the last 24 h, marked as estimated.
- **Attach files** by dragging them into the terminal, and preview images, Markdown, PDF and Office files with `/ver <file>`.
- **Talk outside your projects** with `symphony talk`.
- `Esc` interrupts the turn without closing the chat. `F1` lists every shortcut.

## Your machine stays usable

Builds, tests and installs wait in line, whichever CLI starts them, and each one uses only as many processes as your RAM can take. With six real agents on a 16 GB laptop, a small Rust project peaked at 3.5 GB for all agents, compilers and tools together, and all six delivered their work. It was a single run; the numbers are in [ADR-0028](docs/adr/0028-confiable-y-completo.md).

## Compared with other tools

| | Symphony | Claude Squad | Vibe Kanban, Conductor |
|---|---|---|---|
| Several agents in parallel, one worktree each | Yes | Yes | Yes |
| Hands a running agent to another provider with its context | Yes | No | No |
| Limits builds and tests across agents | Yes | No | No |
| Native on Windows | Yes | No (tmux) | Varies |
| Maturity and community | One author, early | Larger | Larger |

This reflects our own review from [late 2026](docs/research/prevalidacion.md); those projects move fast, so check their docs too.

## Privacy

No telemetry, no server and no proxy: each official CLI uses its own login. One exception, only when you ask for it: `symphony usage --live`, `symphony providers` and the providers screen use your local Claude token and the one from `gh` (for Copilot) to query your own quota (Codex's own CLI answers for Codex). They are never stored or logged. `SYMPHONY_NO_LIVE_QUOTAS=1` turns that off.

## Contributing

Pull requests are open to anyone, in English or Spanish. The steps are in [`CONTRIBUTING.md`](CONTRIBUTING.md#contributing-to-symphony); report security problems as described in [`SECURITY.md`](SECURITY.md).

## License

[MIT](LICENSE)
