use super::*;
use crate::{git::tests::repo, mcp::server::tests::Client, provider::testing::script};
use serde_json::{Value, json};
use std::time::Instant;

/// A session in a sandbox whose vendor CLIs are shell scripts.
struct Stage {
    root: tempfile::TempDir,
    shared: Arc<Shared>,
    actions: Sender<UiAction>,
    events: Receiver<EngineEvent>,
    engine: Option<thread::JoinHandle<()>>,
}

/// Claude: prints `text` as its answer after running `body`.
fn claude(body: &str, text: &str) -> String {
    format!(
        r#"echo "$@" >> "$HOME_DIR/claude-args"; read -r prompt; printf '%s\n' "$prompt" >> "$HOME_DIR/claude-prompts"
echo '{{"type":"system","subtype":"init","session_id":"c-1","model":"opus"}}'
{body}
total=$(awk 'END{{print NR * 0.25}}' "$HOME_DIR/claude-prompts")
echo '{{"type":"result","is_error":false,"result":"{text}","usage":{{"input_tokens":1,"output_tokens":2}},"total_cost_usd":'"$total"'}}'"#
    )
}

/// Codex: runs `body` and answers `text`.
fn codex(body: &str, text: &str) -> String {
    format!(
        r#"cat > "$HOME_DIR/codex-prompt"; echo "$@" > "$HOME_DIR/codex-args"; echo '{{"type":"thread.started","thread_id":"x-1"}}'
{body}
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"{text}"}}}}'
echo '{{"type":"turn.completed","usage":{{}}}}'"#
    )
}

impl Stage {
    fn new(claude: &str, codex: &str, mode: Mode, interactive: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(root.path());
        repo(&paths.project);
        Self::in_root(root, claude, codex, mode, interactive, None)
    }

    fn in_root(
        root: tempfile::TempDir,
        claude: &str,
        codex: &str,
        mode: Mode,
        interactive: bool,
        resume: Option<Session>,
    ) -> Self {
        let paths = Paths::sandbox(root.path());
        let bin = root.path().join("bin");
        let home = format!("HOME_DIR='{}'\n", root.path().display());
        script(&bin.join("claude"), &format!("{home}{claude}"));
        script(&bin.join("codex"), &format!("{home}{codex}"));
        let mut config = Config {
            mode,
            ..Config::default()
        };
        config.seat("tukang=codex").unwrap();
        config.seat("pengawas=kiro").unwrap();
        let setup = Setup {
            config,
            paths,
            path: bin.display().to_string(),
            kd: "/opt/kd".into(),
            interactive,
            resume,
        };
        let (sender, events) = mpsc::channel();
        let (actions, inbox) = mpsc::channel();
        let engine = Engine::new(setup, sender).unwrap();
        let shared = Arc::clone(&engine.shared);
        Self {
            root,
            shared,
            actions,
            events,
            engine: Some(thread::spawn(move || engine.run(&inbox))),
        }
    }

    fn act(&self, action: UiAction) {
        self.actions.send(action).unwrap();
    }

    fn prompt(&self, text: &str) {
        self.act(UiAction::Prompt(text.into()));
    }

    fn client(&self, name: &str) -> Client {
        Client::connect(&self.shared.scratch.path().join(name))
    }

    /// Reads events up to the first that `wanted` maps to something.
    fn until<T>(&self, wanted: impl Fn(&EngineEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let event = self
                .events
                .recv_timeout(deadline - Instant::now())
                .expect("event did not come");
            if let Some(found) = wanted(&event) {
                return found;
            }
        }
    }

    fn finished(&self) -> Option<String> {
        self.until(|event| match event {
            EngineEvent::TurnFinished { error } => Some(error.clone()),
            _ => None,
        })
    }

    fn notice(&self, part: &str) -> String {
        self.until(|event| match event {
            EngineEvent::Notice { text } if text.contains(part) => Some(text.clone()),
            _ => None,
        })
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root.path().join(name)).unwrap_or_default()
    }

    fn close(mut self) -> tempfile::TempDir {
        self.act(UiAction::Quit);
        self.engine.take().unwrap().join().unwrap();
        self.root
    }
}

/// Keeps the orchestrator busy until the test creates `go`.
const HOLD: &str =
    r#"i=0; while [ ! -e "$HOME_DIR/go" ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done"#;

fn release(stage: &Stage) {
    fs::write(stage.root.path().join("go"), "").unwrap();
}

fn delegate(client: &mut Client, role: &str) -> String {
    let text = client
        .call(
            "delegate_task",
            json!({"role": role, "title": "job", "task": "do it"}),
        )
        .unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn wait(client: &mut Client, arguments: Value) -> Value {
    serde_json::from_str(&client.call("task_wait", arguments).unwrap()).unwrap()
}

#[test]
fn a_prompt_runs_resumes_and_is_remembered() {
    let stage = Stage::new(&claude("", "beres"), "", Mode::Ask, true);
    stage
        .until(|event| matches!(event, EngineEvent::LaneOpened { lane: MANDOR, .. }).then_some(()));
    for prompt in ["first", "second"] {
        stage.prompt(prompt);
        assert_eq!(stage.finished(), None);
    }
    assert_eq!(stage.read("claude-args").matches("--resume c-1").count(), 1);
    stage.act(UiAction::Show("usage".into()));
    assert!(stage.notice("input").contains("$0.5000"));
    let root = stage.close();
    let saved = Session::find(&Paths::sandbox(root.path()), None).unwrap();
    assert_eq!(
        (
            saved.title.as_str(),
            saved.history.len(),
            saved.native_id.as_deref()
        ),
        ("first", 2, Some("c-1"))
    );
    // A new kd does not count the old turns again.
    let stage = Stage::in_root(root, &claude("", "beres"), "", Mode::Ask, true, Some(saved));
    stage.prompt("again");
    stage.finished();
    assert_eq!(stage.read("claude-args").matches("--resume c-1").count(), 2);
    stage.act(UiAction::Show("usage".into()));
    stage.notice("$0.7500");
    let root = stage.close();
    let saved = Session::find(&Paths::sandbox(root.path()), None).unwrap();
    // A later kd continues it, with another provider in the seat: that one gets a briefing.
    let stage = Stage::in_root(
        root,
        "exit 1",
        &codex("", "lanjut"),
        Mode::Ask,
        true,
        Some(saved),
    );
    assert!(stage.notice("Resumed").contains("beres"));
    stage.act(UiAction::SetCrew("mandor=codex".into()));
    stage.prompt("third");
    assert_eq!(stage.finished(), None);
    let prompt = stage.read("codex-prompt");
    assert!(
        prompt.contains("User: first")
            && prompt.contains("third")
            && prompt.contains("orchestrator")
    );
    stage.close();
}

#[test]
fn workers_deliver_patches_that_the_lead_applies() {
    let worker = codex(
        r#"echo built > made.txt; echo changed > a.txt; pwd > "$HOME_DIR/cwd""#,
        "built it",
    );
    let stage = Stage::new(&claude(HOLD, "ok"), &worker, Mode::Edits, true);
    stage.prompt("go");
    let mut lead = stage.client("lead");
    let crew = lead.call("crew", json!({})).unwrap();
    assert!(
        crew.contains(r#""available":true"#) && crew.contains("not installed"),
        "{crew}"
    );
    let id = delegate(&mut lead, "worker");
    let result = wait(&mut lead, json!({"task_ids": [id]}));
    let task = &result["tasks"][0];
    assert_eq!(
        (&task["status"], &task["report"], &task["applied"]),
        (&json!("done"), &json!("built it"), &json!(false)),
        "{result}"
    );
    let project = stage.shared.paths.project.clone();
    assert!(!project.join("made.txt").exists());
    assert!(
        !Path::new(stage.read("cwd").trim()).exists(),
        "the worktree is cleaned up"
    );
    assert!(
        lead.call("task_apply", json!({"task_id": id}))
            .unwrap()
            .contains("2 file(s)")
    );
    assert_eq!(
        fs::read_to_string(project.join("made.txt")).unwrap(),
        "built\n"
    );
    assert!(
        lead.call("task_apply", json!({"task_id": id}))
            .unwrap_err()
            .contains("already")
    );
    // Everything was read, so nothing is left to wait for.
    assert_eq!(wait(&mut lead, json!({}))["tasks"], json!([]));
    release(&stage);
    assert_eq!(stage.finished(), None);
    stage.act(UiAction::Undo);
    stage.notice("Reverted 2");
    assert!(!project.join("made.txt").exists());
    stage.prompt("and now");
    stage.finished();
    assert!(stage.read("claude-prompts").contains("The user reverted"));
    stage.close();
}

#[test]
fn a_patch_that_no_longer_fits_points_at_its_branch() {
    let stage = Stage::new(
        &claude(HOLD, "ok"),
        &codex("echo theirs > a.txt", "x"),
        Mode::Yolo,
        true,
    );
    stage.prompt("go");
    let mut lead = stage.client("lead");
    let id = delegate(&mut lead, "tukang");
    wait(&mut lead, json!({}));
    fs::write(stage.shared.paths.project.join("a.txt"), "ours\n").unwrap();
    let error = lead.call("task_apply", json!({"task_id": id})).unwrap_err();
    assert!(error.contains("branch `kd/"), "{error}");
    release(&stage);
    stage.finished();
    let session = lock(&stage.shared.session).clone();
    // The next kd on this session starts numbering after the work that is still on that branch.
    let root = stage.close();
    let stage = Stage::in_root(root, "", "", Mode::Ask, true, Some(session));
    assert_eq!(stage.shared.next_lane.load(Ordering::SeqCst), 2);
    stage.close();
}

#[test]
fn applying_asks_in_ask_mode() {
    let stage = Stage::new(
        &claude(HOLD, "ok"),
        &codex("echo x > made.txt", "x"),
        Mode::Ask,
        true,
    );
    stage.prompt("go");
    let mut lead = stage.client("lead");
    let id = delegate(&mut lead, "tukang");
    wait(&mut lead, json!({}));
    assert!(
        stage.read("codex-args").contains("workspace-write"),
        "a worktree is free to edit"
    );
    for (answer, worked) in [(Decision::Deny, false), (Decision::Once, true)] {
        lead.send(
            "tools/call",
            json!({"name": "task_apply", "arguments": {"task_id": id}}),
        );
        stage.until(|event| match event {
            EngineEvent::Permission { request, reply, .. } => {
                assert!(request.detail.ends_with("made.txt"));
                reply.send(answer).unwrap();
                Some(())
            }
            _ => None,
        });
        assert_eq!(lead.read()["result"]["isError"], !worked);
    }
    release(&stage);
    stage.close();
}

#[test]
fn finished_workers_wake_the_lead() {
    // The orchestrator ends its turn right after delegating. The engine waits and calls it again.
    let lead = claude(&format!(r#"[ -e "$HOME_DIR/go" ] || {{ {HOLD}; }}"#), "ok");
    let stage = Stage::new(&lead, &codex("sleep 0.3", "late result"), Mode::Plan, true);
    stage.prompt("go");
    delegate(&mut stage.client("lead"), "tukang");
    release(&stage);
    assert_eq!(stage.finished(), None);
    let prompts = stage.read("claude-prompts");
    assert_eq!(prompts.lines().count(), 2, "{prompts}");
    assert!(prompts.contains("late result"));
    assert!(stage.read("codex-args").contains("read-only"));
    stage.close();
}

#[test]
fn workers_queue_fail_and_stop() {
    let stage = Stage::new(
        &claude("read -r interrupt", "ok"),
        &codex(r#"echo half > made.txt; sleep 30"#, "never"),
        Mode::Yolo,
        true,
    );
    lock(&stage.shared.config).max_parallel = 1;
    stage.prompt("go");
    let mut lead = stage.client("lead");
    for (arguments, part) in [
        (
            json!({"role": "nobody", "title": "x", "task": "x"}),
            "Pick one of: pengawas, seniman, tukang",
        ),
        (
            json!({"role": "mandor", "title": "x", "task": "x"}),
            "no crew member",
        ),
        (
            json!({"role": "tukang", "title": " ", "task": "x"}),
            "`title` is required",
        ),
        (
            json!({"role": "pengawas", "title": "x", "task": "x"}),
            "not installed",
        ),
    ] {
        let error = lead.call("delegate_task", arguments).unwrap_err();
        assert!(error.contains(part), "{error}");
    }
    let (first, second) = (delegate(&mut lead, "tukang"), delegate(&mut lead, "tukang"));
    thread::sleep(Duration::from_millis(500));
    let states = wait(&mut lead, json!({"timeout_seconds": 1}));
    assert_eq!(
        (&states["tasks"][0]["status"], &states["tasks"][1]["status"]),
        (&json!("running"), &json!("queued"))
    );
    assert!(
        lead.call("task_apply", json!({"task_id": first}))
            .unwrap_err()
            .contains("finished")
    );
    assert!(
        lead.call("task_wait", json!({"task_ids": ["t99"]}))
            .unwrap_err()
            .contains("t99")
    );
    lead.call("task_cancel", json!({"task_id": second}))
        .unwrap();
    assert_eq!(
        wait(&mut lead, json!({"task_ids": [second]}))["tasks"][0]["status"],
        "cancelled"
    );
    stage.act(UiAction::Prompt("too early".into()));
    stage.notice("still working");
    let start = Instant::now();
    stage.act(UiAction::Cancel);
    stage.finished();
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(
        lock(&stage.shared.tasks)
            .iter()
            .all(|task| task_status(task) != "running")
    );
    assert!(
        lead.call(
            "delegate_task",
            json!({"role": "tukang", "title": "x", "task": "x"})
        )
        .unwrap_err()
        .contains("stopped")
    );
    stage.close();
}

fn task_status(task: &crew::Task) -> Value {
    task.view()["status"].clone()
}

#[test]
fn failed_workers_say_why_and_keep_partial_work() {
    let body = r#"cat >/dev/null; echo half > made.txt; echo '{"type":"turn.failed","error":{"message":"no quota"}}'"#;
    let stage = Stage::new(&claude(HOLD, "ok"), body, Mode::Yolo, true);
    stage.prompt("go");
    let mut lead = stage.client("lead");
    delegate(&mut lead, "tukang");
    let result = wait(&mut lead, json!({}));
    let report = result["tasks"][0]["report"].as_str().unwrap();
    assert_eq!(result["tasks"][0]["status"], "failed");
    assert!(
        report.contains("no quota") && report.contains("branch `kd/"),
        "{report}"
    );
    release(&stage);
    stage.close();
}

#[test]
fn the_artist_puts_images_in_the_project() {
    let home =
        r#"d="$HOME_DIR/home/.codex/generated_images/x-1"; mkdir -p "$d"; echo png > "$d/cat.png""#;
    let stage = Stage::new(&claude(HOLD, "ok"), &codex(home, "a cat"), Mode::Ask, true);
    stage.prompt("go");
    let mut lead = stage.client("lead");
    let id = delegate(&mut lead, "artist");
    let image = wait(&mut lead, json!({}))["tasks"][0]["images"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert!(image.ends_with(&format!(".kd/assets/{id}/cat.png")) && Path::new(&image).exists());
    release(&stage);
    stage.finished();
    stage.close();
    // A hostile `.kd` link is not followed.
    let stage = Stage::new("", "", Mode::Ask, true);
    std::os::unix::fs::symlink("/tmp", stage.shared.paths.project.join(".kd")).unwrap();
    assert!(
        stage
            .shared
            .keep_images(&["/x/y.png".into()], "t")
            .is_empty()
    );
    fs::remove_file(stage.shared.paths.project.join(".kd")).unwrap();
    assert!(
        stage
            .shared
            .keep_images(&["/x/y.png".into(), "/".into()], "t")
            .is_empty()
    );
    stage.close();
}

#[test]
fn skills_reach_everyone() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::sandbox(root.path());
    repo(&paths.project);
    let skill = paths.home.join(".claude/skills/ship/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(
        &skill,
        "---\nname: ship\ndescription: Ships it.\n---\nRun the release.\n",
    )
    .unwrap();
    let stage = Stage::in_root(root, &claude("", "ok"), "", Mode::Ask, true, None);
    let mut crew = stage.client("crew");
    assert!(
        crew.call("list_skills", json!({}))
            .unwrap()
            .contains("ship")
    );
    assert!(
        crew.call("use_skill", json!({"name": "ship"}))
            .unwrap()
            .contains("Run the release.")
    );
    assert!(
        crew.call("use_skill", json!({"name": "x"}))
            .unwrap_err()
            .contains("list_skills")
    );
    assert!(
        crew.call("delegate_task", json!({}))
            .unwrap_err()
            .contains("no tool")
    );
    crew.send("tools/list", json!({}));
    assert_eq!(crew.read()["result"]["tools"].as_array().unwrap().len(), 2);
    let mut lead = stage.client("lead");
    lead.send("tools/list", json!({}));
    assert_eq!(lead.read()["result"]["tools"].as_array().unwrap().len(), 7);
    stage.prompt("/ship v2");
    stage.finished();
    stage.prompt("/unknown thing");
    stage.finished();
    let prompts = stage.read("claude-prompts");
    assert!(
        prompts.contains("Run the release.")
            && prompts.contains("User input: v2")
            && prompts.contains("/unknown thing")
    );
    stage.act(UiAction::Show("skills".into()));
    stage.notice("/ship (claude)");
    stage.close();
}

#[test]
fn settings_change_during_a_session() {
    let stage = Stage::new(&claude("", "ok"), "", Mode::Ask, true);
    stage.act(UiAction::SetMode(Mode::Plan));
    stage.until(|event| {
        matches!(event, EngineEvent::ModeChanged { mode: Mode::Plan }).then_some(())
    });
    stage.act(UiAction::SetCrew("tukang=kiro".into()));
    let crew = stage.until(|event| match event {
        EngineEvent::CrewChanged { crew } => Some(crew.clone()),
        _ => None,
    });
    assert!(crew.contains(&("tukang".into(), "kiro".into())));
    stage.act(UiAction::SetCrew("nonsense".into()));
    stage.notice("role=provider");
    for (what, part) in [
        ("crew", "tukang = kiro"),
        ("mcp", "No MCP"),
        ("skills", "No skills"),
        ("diff", "No changes"),
        ("x", "Nothing to show"),
    ] {
        stage.act(UiAction::Show(what.into()));
        stage.notice(part);
    }
    stage.act(UiAction::Undo);
    stage.notice("nothing to undo");
    stage.prompt("hi");
    stage.finished();
    stage.act(UiAction::Undo);
    stage.notice("No files had changed");
    let before = lock(&stage.shared.session).id.clone();
    stage.act(UiAction::NewSession);
    stage.notice("New session");
    assert_ne!(lock(&stage.shared.session).id, before);
    stage.close();
}

#[test]
fn a_broken_lead_is_replaced_next_time() {
    let flaky = format!(
        r#"if [ ! -e "$HOME_DIR/once" ]; then touch "$HOME_DIR/once"; echo bad >&2; exit 1; fi
{}"#,
        claude("", "ok")
    );
    let stage = Stage::new(&flaky, "", Mode::Ask, true);
    stage.prompt("a");
    assert!(stage.finished().unwrap().contains("bad"));
    stage.prompt("b");
    assert_eq!(stage.finished(), None);
    stage.close();
}

#[test]
fn grants_cover_what_was_asked_and_no_more() {
    let stage = Stage::new("", "", Mode::Ask, true);
    let host = LaneHost {
        shared: Arc::clone(&stage.shared),
        lane: 3,
        cancel: Cancel::default(),
    };
    let project = stage.shared.paths.project.display().to_string();
    let request = |kind, title: &str, detail: &str| PermissionRequest {
        title: title.into(),
        detail: detail.into(),
        kind,
    };
    let ask = |request: PermissionRequest, answer| {
        thread::scope(|scope| {
            let asked = scope.spawn(|| host.ask(request));
            stage.until(|event| match event {
                EngineEvent::Permission { lane: 3, reply, .. } => {
                    reply.send(answer).unwrap();
                    Some(())
                }
                _ => None,
            });
            asked.join().unwrap()
        })
    };
    assert_eq!(
        ask(request(ToolKind::Execute, "Bash", "ls"), Decision::Session),
        Decision::Session
    );
    assert_eq!(
        host.ask(request(ToolKind::Execute, "Bash", "ls")),
        Decision::Once
    );
    assert_eq!(
        ask(
            request(ToolKind::Execute, "Bash", "rm -rf ."),
            Decision::Deny
        ),
        Decision::Deny
    );
    ask(
        request(ToolKind::Edit, "Write", &format!("{project}/a.txt")),
        Decision::Session,
    );
    assert_eq!(
        host.ask(request(ToolKind::Edit, "Edit", &format!("{project}/b.txt"))),
        Decision::Once
    );
    assert_eq!(
        ask(
            request(ToolKind::Edit, "Write", "/etc/passwd"),
            Decision::Session
        ),
        Decision::Session
    );
    assert_eq!(
        ask(
            request(ToolKind::Edit, "Write", "/etc/passwd"),
            Decision::Deny
        ),
        Decision::Deny
    );
    host.cancel.cancel();
    assert_eq!(
        host.ask(request(ToolKind::Other, "web", "x")),
        Decision::Deny
    );
    stage.close();
}

#[test]
fn nobody_home_means_no() {
    let stage = Stage::new("", "", Mode::Ask, false);
    let host = LaneHost {
        shared: Arc::clone(&stage.shared),
        lane: 1,
        cancel: Cancel::default(),
    };
    let request = PermissionRequest {
        title: "Bash".into(),
        detail: "ls".into(),
        kind: ToolKind::Execute,
    };
    assert_eq!(host.ask(request), Decision::Deny);
    stage.close();
}

#[test]
fn three_vendors_work_one_session_at_the_same_time() {
    let image = r#"d="$HOME_DIR/home/.codex/generated_images/x-1"; mkdir -p "$d"; echo png > "$d/hero.png"
i=0; while [ ! -e "$HOME_DIR/built" ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done"#;
    let stage = Stage::new(&claude(HOLD, "ok"), &codex(image, "drawn"), Mode::Ask, true);
    // Antigravity answers in ACP. The artist finishes only after it built something.
    script(
        &stage.root.path().join("bin/agy"),
        &format!(
            r#"ok() {{ read -r line; printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$1" "$2"; }}
ok 1 '{{"authMethods":[{{"id":"oauth-personal"}}]}}'
ok 2 '{{}}'
ok 3 '{{"sessionId":"a-1","configOptions":[{{"id":"model","category":"model","currentValue":"gemini-neon","options":[{{"value":"gemini-neon","name":"Neon"}}]}}]}}'
id=4; read -r line
while case "$line" in *'"session/prompt"'*) false ;; esac; do
  printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"; id=$((id+1)); read -r line || exit 1
done
echo login > login.rs; touch '{home}/built'
echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"a-1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"built"}}}}}}}}'
printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
read -r end"#,
            home = stage.root.path().display()
        ),
    );
    stage.act(UiAction::SetCrew("tukang=antigravity:neon".into()));
    stage.until(|event| matches!(event, EngineEvent::CrewChanged { .. }).then_some(()));
    stage.prompt("a login page with a hero image");
    let mut lead = stage.client("lead");
    let (artist, builder) = (
        delegate(&mut lead, "seniman"),
        delegate(&mut lead, "tukang"),
    );
    let built = wait(&mut lead, json!({"task_ids": [builder]}))["tasks"][0].clone();
    let drawn = wait(&mut lead, json!({"task_ids": [artist]}))["tasks"][0].clone();
    assert_eq!(
        (&built["status"], &built["report"]),
        (&json!("done"), &json!("built")),
        "{built}"
    );
    assert!(built["changes"].as_str().unwrap().contains("login.rs"));
    assert_eq!(drawn["status"], "done", "{drawn}");
    assert!(drawn["images"][0].as_str().unwrap().ends_with("hero.png"));
    release(&stage);
    assert_eq!(stage.finished(), None);
    stage.close();
}
