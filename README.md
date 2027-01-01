<!-- Classification: PUBLIC -->
<h1 align="center">kd</h1>
<p align="center"><b>Claude Code, Antigravity, Kiro and Codex in one terminal.</b></p>

Pick any model from the subscriptions you already have and talk to it. Tell it to delegate, and it puts models of the other vendors to work in the same session.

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
kd
```

Then type:

- `/login` to sign in to a provider
- `/model` to pick the model you want to talk to

kd never picks one for you. It remembers your last pick.

<p align="center"><img src="docs/images/model.png" alt="The model picker lists the models of every provider by name, and says which provider still needs a login" width="820"></p>

kd drives the official CLI of each vendor, so install the ones you want to use. Signing in happens in the vendor's own flow. **kd never reads, stores or sends your credentials.**

| Provider | CLI | `kd login` opens |
| --- | --- | --- |
| Claude Code | `claude` | Claude subscription, or `--method console` / `sso` |
| Antigravity | `agy` | Google account |
| Kiro | `kiro-cli` 3.14 or newer | Kiro's browser login, or `--method device` |
| Codex | `codex` | ChatGPT account, or `--method device` |

In a shell, `kd login <provider>`, `kd models` and `kd doctor` do the same.

## Full access

**kd never asks for permission.** Every agent may edit files and run any command as you, on your whole machine, and there is no mode to change that. Use it on projects you trust, and keep your work in git. To be careful with something, run kd in a container or a virtual machine.

## Let models work together

<p align="center"><img src="docs/images/agents.png" alt="A Claude model delegates to a Gemini and a GPT model; a small list in the top right corner shows what each one is doing" width="820"></p>

There are no fixed roles. Just say it:

> You are the orchestrator. Delegate the login form to Gemini Neon and the hero image to GPT, then check the result.

- Each task runs in the background, in its own git worktree. Its changes come back as a patch that the model you talk to brings in.
- A small list in the top right corner shows who is working. Tab on an empty prompt looks over their shoulder.
- Generated images land in `.kd/assets/`.

Switch with `/model` whenever you like. Another model of the same provider continues the session. One of another provider gets a briefing on the conversation so far.

## Skills and MCP, already there

kd finds what you set up in other harnesses and shares it with every model.

- **Skills** from Claude Code (plugins included), Codex, Antigravity, Kiro and the project. Type `/` to use one, or let the model pick.
- **MCP servers** from the same places. Run `kd mcp` to see them.

A server that a repository ships does not run until you say so: `kd mcp trust <name>`. If its definition changes, kd asks again. Hooks in a repository's `.claude` directory stay off until you trust that directory in Claude Code itself, and Kiro always runs with the workspace untrusted.

## Good to know

| Key | |
| --- | --- |
| Enter | Send. While a model works, it queues up |
| Alt+Enter or Ctrl+J | New line |
| Tab on an empty prompt | Look at the next agent |
| Esc | Stop the turn |
| Shift+drag | Select text |

The line at the bottom shows the model, the folder, how full the context is, tokens in and out, and tokens per second. A provider that does not report one of them leaves it out.

`/undo` puts your files back to before the last prompt. `/diff`, `/usage`, `/new` and `/help` do what they say.

```sh
kd -c                                  # continue the last session here
kd sessions                            # all of them, then kd --resume <id>
kd run "fix the failing test"          # no interface, for scripts
git diff | kd run "review this" -      # with standard input
kd run -m codex "..."                  # with another model, this once
kd run --json "..."                    # every event as a line of JSON
kd init                                # write ~/.config/kd/config.toml
```

## Limits

- Needs a git repository for worktrees and undo. Without one, workers share your directory.
- `/undo` covers files git does not ignore. It cannot take back what a command did elsewhere.
- Antigravity has no way to ask whether you are signed in, so `kd doctor` says it does not know.
- kd does not control what Antigravity loads from a repository by itself. Open repositories you do not know with another provider.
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
