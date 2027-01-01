<h1 align="center">kd</h1>
<p align="center"><b>KerjainDong.</b> One terminal, a whole crew of coding agents.</p>
<p align="center"><sub>Classification: PUBLIC</sub></p>

Claude plans. Gemini builds. GPT draws. Kiro reviews. Same session, one prompt, and you keep your own subscriptions.

```sh
curl -fsSL https://raw.githubusercontent.com/kodin00/kd/master/install.sh | sh
```

That downloads one ready-made binary, checks its SHA-256 and puts it in `~/.local/bin`. Nothing to compile, no sudo.

| | x64 | arm64 |
| --- | --- | --- |
| **Linux** | yes | yes |
| **macOS** | builds from source | yes (Apple silicon) |

An Intel Mac has no ready-made binary yet. There the same script builds kd, which needs `git` and Rust or [mise](https://mise.jdx.dev). Set `KD_INSTALL_DIR` to install somewhere else.

## Start

```sh
kd login claude        # or antigravity, kiro, codex
kd doctor              # who is installed and signed in
kd                     # kerjain dong
```

kd drives the official CLI of each vendor, so install the ones you want to use. Signing in happens in the vendor's own flow. **kd never reads, stores or sends your credentials.**

| Provider | CLI | `kd login` opens |
| --- | --- | --- |
| Claude Code | `claude` | Claude subscription, or `--method console` / `sso` |
| Antigravity | `agy` | Google account |
| Kiro | `kiro-cli` 3.14 or newer | Kiro's browser login, or `--method device` |
| Codex | `codex` | ChatGPT account, or `--method device` |

## The crew

<p align="center"><img src="docs/images/crew.png" alt="The mandor hands out three tasks; a small box in the top right corner shows what each worker is doing" width="820"></p>

| Seat | Default | Job |
| --- | --- | --- |
| **mandor** | `claude:opus` | The orchestrator. Talks to you, splits the work, checks the result |
| **tukang** | `antigravity:neon` | Builds. Every task gets its own git worktree |
| **seniman** | `codex` | Makes image assets, saved in `.kd/assets/` |
| **pengawas** | `kiro` | Inspects the work for bugs and holes |

The mandor hands out work by itself, several jobs at a time. A worker in a worktree cannot touch your files: its changes come back as a patch, and the mandor has to apply it.

Any seat takes any provider, model and effort:

```sh
kd --crew mandor=claude:opus/high --crew tukang=antigravity:neon   # this session
kd init                                                            # .kd/config.toml, for this project
kd init --user                                                     # ~/.config/kd/config.toml, for you
```

Or `/crew tukang=kiro` in the middle of a session. When the mandor's seat changes hands, the new one gets a briefing on the conversation so far. Add seats of your own in the config: a name, a provider and one line on what it is good at.

## Skills and MCP, already there

kd finds what you set up in other harnesses and shares it with the whole crew.

- **Skills** from Claude Code (plugins included), Codex, Antigravity, Kiro and the project. Type `/` to use one, or let an agent pick.
- **MCP servers** from the same places. Run `kd mcp` to see them.

A server that a repository ships does not run until you say so: `kd mcp trust <name>`. If its definition changes, kd asks again. Hooks in a repository's `.claude` directory stay off until you trust that directory in Claude Code itself, and Kiro always runs with the workspace untrusted.

## Modes

<p align="center"><img src="docs/images/permission.png" alt="A permission prompt that spells out the command a worker wants to run" width="820"></p>

| Mode | Edits | Commands |
| --- | --- | --- |
| `plan` | no | no |
| `ask` (default) | asks | asks |
| `edits` | yes, inside the project | asks |
| `yolo` | yes | yes |

Shift+Tab switches between the first three. `yolo` has to be typed.

Codex is the exception: it cannot ask in the mode kd uses, so its own sandbox decides. In `plan` and `ask` it can only read your project, and in `edits` it can also write there.

## Good to know

| Key | |
| --- | --- |
| Enter | Send. While the crew works, it queues up |
| Alt+Enter or Ctrl+J | New line |
| Tab on an empty prompt | Look over a worker's shoulder |
| Esc | Stop the turn |
| Shift+drag | Select text |

`/undo` puts your files back to before the last prompt. `/diff`, `/usage`, `/new` and `/help` do what they say.

```sh
kd -c                                  # continue the last session here
kd sessions                            # all of them, then kd --resume <id>
kd run "fix the failing test"          # no interface, for scripts
git diff | kd run "review this" -      # with standard input
kd run --json "..."                    # every event as a line of JSON
```

In `kd run` nobody is there to answer a permission prompt, so the answer is no. Pass `--mode edits` or `--mode yolo` when you mean it.

## Limits

- Needs a git repository for worktrees and undo. Without one, workers share your directory.
- `/undo` covers files git does not ignore. It cannot take back what a command did elsewhere.
- Antigravity has no way to ask whether you are signed in, so `kd doctor` says it does not know.
- kd does not control what Antigravity loads from a repository by itself. Open repositories you do not know with another mandor.
- Not on Windows. WSL should do.
- MCP servers bundled in plugins, and OAuth logins another harness holds for a server, do not carry over.

## Build it

```sh
mise install && mise run install-hooks
mise run ci        # lint, tests, 90% coverage, audit
```

Read [AGENTS.md](AGENTS.md) first, whether you are a person or not. Report security problems as [SECURITY.md](SECURITY.md) says.

## Thanks

The idea comes from [T3 Code](https://github.com/pingdotgg/t3code), which does this with a GUI. See [THIRD_PARTY.md](THIRD_PARTY.md). kd is not affiliated with Anthropic, Google, AWS, OpenAI or T3.

MIT licensed.
