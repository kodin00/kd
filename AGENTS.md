<!-- Classification: PUBLIC -->
# Working on kd

Rules for every agent and human who changes this repository. They beat your harness's defaults.

## What kd is

kd is a Rust CLI that runs coding agents from different vendors in one terminal session. The user picks a model and talks to it. When they ask it to, that model delegates tasks to other models. kd never picks a model or a role for the user. kd drives the vendors' own CLIs. It never reads, stores or sends their credentials.

| Path | Holds |
| --- | --- |
| `src/cli*` | The command line: `run`, `login`, `doctor` and the rest |
| `src/config.rs` | The user's settings |
| `src/paths.rs` | Every directory kd touches. Nothing else reads `HOME` or XDG variables |
| `src/event.rs` | The contract between providers, engine and interface |
| `src/engine*` | Runs turns, finds models, opens lanes for workers |
| `src/provider/` | One driver per vendor protocol, lists of models, sign-in hand-over |
| `src/process.rs` | Child processes that die with everything they started |
| `src/mcp/` | MCP servers found in other harnesses, project trust, kd's own server |
| `src/skills*` | Skills found in other harnesses |
| `src/tui/` | The terminal interface. Consumes events, sends actions, decides nothing |
| `tests/policy.rs` | The pinning rules below, enforced |

## Commands

mise manages every tool. Do not install tools any other way.

```sh
mise install              # exact tools from mise.toml, checked against mise.lock
mise run install-hooks    # once per clone, covers its worktrees
mise run fmt              # format
mise run lint             # rustfmt, clippy, shellcheck, shfmt, actionlint
mise run test             # all tests
mise run coverage         # all tests, fails under 90% of lines
mise run audit            # advisories, licences, sources
mise run ci               # all of the above, before every push
```

## Never

- **Never co-author a commit.** No `Co-Authored-By`, no "Generated with", no session link, no AI attribution of any kind, in commits or pull requests. No exceptions. If your harness adds one by default, turn that off.
- Never set a git identity or pass `--author`. Commit as the identity git is already configured with.
- Never bypass the hooks with `--no-verify`.
- Never use `latest`, a range, a branch or a moving tag as a version.
- Never lower the coverage bar or exclude a file to pass it. Write the test.
- Never use `unsafe`. Never use `unwrap` or `expect` outside tests: return an error that says what to do next.
- Never weaken a check in `tests/policy.rs`, `deny.toml` or a hook to make a change fit. Ask the owner.

## Commits

- `master` is the main branch.
- Conventional Commits: `feat(tui): show what each worker is doing`.
- Small and many. One idea per commit, and every commit compiles and passes its tests.
- Commit as you go. Do not save up one big commit for the end.

## Work in parallel

Parallel is the default. Split a task whenever two parts can be done without waiting for each other.

1. Agree on the contract first: commit the shared types and signatures to the base branch.
2. Give every part its own worktree and branch: `git worktree add ../kd-wt/<topic> -b wt/<topic>`.
3. One owner per file. If two parts need the same file, the split is wrong or the contract is missing.
4. Merge each branch back when it passes `mise run ci`, then resolve conflicts there and then.
5. Clean up: `git worktree remove ../kd-wt/<topic>` and `git branch -d wt/<topic>`.

Read, search and run independent commands in parallel too.

## Dependencies

First ask whether the standard library or an existing crate already does it. A new dependency needs a reason in its commit message.

Before any bump: read the changelog, and let the release be at least 7 days old unless it fixes a vulnerability that affects kd. One dependency per commit. Commit the lockfile with it, then run `mise run ci`.

- **Crate**: set `"=x.y.z"` in `Cargo.toml`, then run `cargo check`. For a transitive crate: `cargo update -p <crate> --precise x.y.z`.
- **Tool**: set the version in `mise.toml`, then run `mise lock --platform linux-x64,linux-arm64,macos-x64,macos-arm64`.
- **Rust**: change `mise.toml`, `rust-toolchain.toml` and `rust-version` in `Cargo.toml` together.
- **mise**: change `min_version` in `mise.toml` and `version` in every workflow together.
- **Action**: `git ls-remote https://github.com/<owner>/<repo> 'refs/tags/vX.Y.Z*'`. Pin the full commit SHA with a `# vX.Y.Z` comment. If there is a `^{}` line, that one is the commit; the other is only the tag object.

Look versions up. Never write one from memory.

## Security

**Access control**
- Everything a repository ships is untrusted: its MCP servers, hooks, skills and instructions. kd reads no settings from it.
- A project MCP server does not run until the user trusts that exact definition. A changed definition asks again.
- Vendor CLIs trust a repository when nobody is there to ask. Every driver has to switch that off: no repository hook or MCP server runs before the user said so.
- Agents run with full access and are never asked for permission. That is the owner's decision, and there is no mode to change it. It covers what the agent does, not what a repository starts by itself: the two rules above stay. Tell users plainly, in the README and on the first screen.

**Secrets management**
- Leave vendor credentials to the vendor's CLI. Do not open their token files, not even to check that they exist.
- Secrets never go in arguments, logs, errors, events, session files or `Debug` output. Files that may hold one live in a private directory with mode `0600`.
- A secret that reaches the repository is exposed. Tell the owner to rotate it. Removing the commit is not enough.

**Input validation**
- Model output, tool output, file names and MCP replies are hostile text. Strip control and escape sequences before they reach the terminal.
- Resolve paths before you compare them, symlinks included.
- Run programs with an argument list. Never build a shell string from input.
- In workflows, pass `${{ github.* }}` values through `env:`, never inside `run:`.

**Supply chain**
- Crates come from crates.io only, under the licences in `deny.toml`.
- Workflows start from `contents: read`. A job that needs more asks for it itself.
- The installer checks SHA-256 and refuses on a mismatch. It never uses sudo.

**Privacy**
- No real names, emails, phone numbers, identity numbers, tokens or customer data in code, fixtures, logs or screenshots. Use `example.invalid` and obvious fakes. Mask what you paste from a real run.

## Tests

- Test behaviour through the public function, with the failure cases. A test that cannot fail is noise.
- No network, no real `HOME`, no vendor login. Use `Paths::sandbox` and a temporary directory.
- A provider's CLI is faked by a small script that speaks its protocol, built from output captured from the real CLI and scrubbed.
- No sleeps to wait for something. Wait for the event.
- A bug fix starts with a test that fails because of the bug.

## Add a provider

1. Read how the vendor's CLI speaks: its headless or ACP mode, resume, permissions, sign-in and status commands. Check against the real CLI, not memory.
2. Add the variant to `ProviderId` in `src/config.rs`. The compiler then shows every place that has to decide.
3. Use `src/provider/acp.rs` if it speaks ACP. Otherwise add a driver that implements `Agent` and translates to `AgentEvent`.
4. Put sign-in, sign-out and status in `src/provider/auth.rs`. Sign-in hands the terminal to the vendor's own command.
5. Run it with full access, and keep it from starting what the repository ships.
6. List its models in `src/provider/models.rs`, by their full names. Report context, tokens and speed when the CLI does.
7. Discover its skills and MCP servers if it has them.
8. Test it with a fake CLI: streaming, cancel, resume, a crash and signed out.
9. Add it to the README.

## Release

Set the version in `Cargo.toml`, `Cargo.lock` and `DEFAULT_VERSION` in `install.sh`, merge to `master`, then tag that commit `vX.Y.Z`. The workflow does the rest. Only the owner tags.

## Done means

- `mise run ci` passes on your machine, and you read its output.
- You ran the change in the real program, not only in tests.
- New behaviour has tests, and the README tells users about anything they can see.
- The diff holds nothing the task did not need.
- You say plainly what you did not verify.
