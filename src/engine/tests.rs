use super::*;
use crate::{git::tests::repo, mcp::server::tests::Client, provider::testing::script};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

/// A session in a sandbox whose vendor CLIs are shell scripts.
struct Stage {
    root: tempfile::TempDir,
    shared: Arc<Shared>,
    actions: Sender<UiAction>,
    events: Receiver<EngineEvent>,
    engine: Option<thread::JoinHandle<()>>,
}

/// Claude as the user's model: answers `text` after running `body`.
fn claude(body: &str, text: &str) -> String {
    format!(
        r#"echo "$@" >> "$HOME_DIR/claude-args"; read -r prompt; printf '%s\n' "$prompt" >> "$HOME_DIR/claude-prompts"
echo '{{"type":"system","subtype":"init","session_id":"c-1","model":"boss"}}'
{body}
total=$(awk 'END{{print NR * 0.25}}' "$HOME_DIR/claude-prompts")
echo '{{"type":"result","is_error":false,"result":"{text}","usage":{{"input_tokens":1,"output_tokens":2}},"total_cost_usd":'"$total"'}}'"#
    )
}

/// Claude again, for a delegated task: runs `body` and answers `text`.
fn worker(body: &str, text: &str) -> String {
    format!(
        r#"read -r prompt; printf '%s\n' "$prompt" > "$HOME_DIR/worker-prompt"
echo '{{"type":"system","subtype":"init","session_id":"w-1","model":"helper"}}'
{body}
echo '{{"type":"result","is_error":false,"result":"{text}","usage":{{"input_tokens":1,"output_tokens":2}}}}'"#
    )
}

/// Kiro or Antigravity, which speak ACP: runs `body` and answers `text`.
fn acp(body: &str, text: &str) -> String {
    format!(
        r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"session/new"'*) echo '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"sessionId":"a-1","configOptions":[{{"id":"model","category":"model","currentValue":"gemini-4-neon","options":[{{"value":"gemini-4-neon","name":"Gemini 4 Neon"}}]}}]}}}}' ;;
    *'"session/prompt"'*) printf '%s\n' "$line" > "$HOME_DIR/acp-prompt"
{body}
      echo '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"a-1","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"{text}"}}}}}}}}'
      echo '{{"jsonrpc":"2.0","id":'"$id"',"result":{{"stopReason":"end_turn"}}}}' ;;
    *) [ -n "$id" ] && echo '{{"jsonrpc":"2.0","id":'"$id"',"result":{{}}}}' ;;
  esac
done"#
    )
}

fn model(provider: ProviderId, id: &str, name: &str) -> ModelInfo {
    ModelInfo {
        provider,
        id: id.into(),
        name: name.into(),
        about: String::new(),
        efforts: vec!["low".into(), "high".into()],
    }
}

fn boss() -> Choice {
    Choice {
        model: model(ProviderId::Claude, "boss", "Claude Boss"),
        effort: None,
    }
}

impl Stage {
    fn new(lead: &str, worker: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths::sandbox(root.path());
        repo(&paths.project);
        models::remember(&paths, &boss()).unwrap();
        Self::in_root(root, lead, worker, None)
    }

    fn in_root(root: tempfile::TempDir, lead: &str, worker: &str, resume: Option<Session>) -> Self {
        let paths = Paths::sandbox(root.path());
        let bin = root.path().join("bin");
        let home = format!("HOME_DIR='{}'\n", root.path().display());
        // One CLI plays both parts, as the real one does.
        script(
            &bin.join("claude"),
            &format!(
                "{home}case \"$*\" in\n*'--model helper'*)\n{worker}\n;;\n*)\n{lead}\n;;\nesac"
            ),
        );
        let setup = Setup {
            config: Config::default(),
            paths,
            path: bin.display().to_string(),
            kd: "/opt/kd".into(),
            model: None,
            resume,
        };
        let (sender, events) = mpsc::channel();
        let (actions, inbox) = mpsc::channel();
        let engine = Engine::new(setup, sender).unwrap();
        let shared = Arc::clone(&engine.shared);
        lock(&shared.offers).extend([
            (
                ProviderId::Claude,
                vec![
                    boss().model,
                    model(ProviderId::Claude, "helper", "Claude Helper"),
                ],
            ),
            (
                ProviderId::Antigravity,
                vec![model(
                    ProviderId::Antigravity,
                    "gemini-4-neon",
                    "Gemini 4 Neon",
                )],
            ),
        ]);
        Self {
            root,
            shared,
            actions,
            events,
            engine: Some(thread::spawn(move || engine.run(&inbox))),
        }
    }

    fn install(&self, name: &str, body: &str) {
        let home = format!("HOME_DIR='{}'\n", self.root.path().display());
        script(
            &self.root.path().join("bin").join(name),
            &format!("{home}{body}"),
        );
    }

    fn picked(&self) -> String {
        self.until(|event| match event {
            EngineEvent::ModelChanged { model } => Some(model.name.clone()),
            _ => None,
        })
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

/// Keeps the user's model busy until the test creates `go`.
const HOLD: &str =
    r#"i=0; while [ ! -e "$HOME_DIR/go" ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done"#;

fn release(stage: &Stage) {
    fs::write(stage.root.path().join("go"), "").unwrap();
}

fn delegate(client: &mut Client, model: &str) -> String {
    let text = client
        .call(
            "delegate_task",
            json!({"model": model, "title": "job", "task": "do it"}),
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
    let stage = Stage::new(&claude("", "answer"), "");
    assert_eq!(stage.picked(), "Claude Boss");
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
            saved.native_id.as_deref(),
            saved.model.as_ref(),
        ),
        ("first", 2, Some("c-1"), Some(&boss()))
    );
    // A new kd does not count the old turns again.
    let stage = Stage::in_root(root, &claude("", "answer"), "", Some(saved));
    assert!(stage.notice("Resumed").contains("answer"));
    stage.prompt("again");
    stage.finished();
    assert_eq!(stage.read("claude-args").matches("--resume c-1").count(), 2);
    stage.act(UiAction::Show("usage".into()));
    stage.notice("$0.7500");
    stage.close();
}

#[test]
fn another_model_takes_over_the_conversation() {
    let stage = Stage::new(&claude("", "answer"), &claude("", "helped"));
    stage.install("agy", &acp("", "continued"));
    assert_eq!(stage.picked(), "Claude Boss");
    stage.prompt("first");
    stage.finished();
    // The same provider continues its own session.
    stage.act(UiAction::SetModel("claude:helper/high".into()));
    assert_eq!(stage.picked(), "Claude Helper");
    stage.prompt("second");
    assert_eq!(stage.finished(), None);
    let args = stage.read("claude-args");
    let last = args.rsplit("--input-format").next().unwrap();
    for part in ["--model helper", "--effort high", "--resume c-1"] {
        assert!(last.contains(part), "{part} in {last}");
    }
    // Another one gets a briefing.
    stage.act(UiAction::SetModel("neon".into()));
    assert_eq!(stage.picked(), "Gemini 4 Neon");
    stage.prompt("third");
    assert_eq!(stage.finished(), None);
    let prompt = stage.read("acp-prompt");
    assert!(
        prompt.contains("User: first") && prompt.contains("third"),
        "{prompt}"
    );
    // A pick that fails changes nothing.
    for (wanted, part) in [
        ("llama", "no model like `llama`"),
        ("claude:boss/ultra", "It takes: low, high"),
        (":", "no model like"),
        ("/high", "say which model"),
    ] {
        stage.act(UiAction::SetModel(wanted.into()));
        stage.notice(part);
    }
    let paths = stage.shared.paths.clone();
    assert_eq!(models::last(&paths).unwrap().model.name, "Gemini 4 Neon");
    // The user may know a model that the list leaves out.
    stage.act(UiAction::SetModel("claude:boss-2".into()));
    assert_eq!(stage.picked(), "boss-2");
    stage.close();
}

#[test]
fn nothing_runs_before_a_model_is_picked() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::sandbox(root.path());
    repo(&paths.project);
    let stage = Stage::in_root(root, &claude("", "answer"), "", None);
    stage.prompt("hi");
    assert!(stage.finished().unwrap().contains("Pick a model first"));
    stage.act(UiAction::SetModel("claude".into()));
    assert_eq!(stage.picked(), "Claude Boss");
    stage.prompt("hi");
    assert_eq!(stage.finished(), None);
    stage.close();
}

#[test]
fn every_provider_says_what_it_offers() {
    let stage = Stage::new("exit 1", "");
    stage.act(UiAction::ListModels);
    let mut waiting = ProviderId::ALL.to_vec();
    while !waiting.is_empty() {
        let (provider, problem) = stage.until(|event| match event {
            EngineEvent::Models {
                provider, problem, ..
            } => Some((*provider, problem.clone())),
            _ => None,
        });
        assert!(problem.is_some(), "{provider}");
        waiting.retain(|id| *id != provider);
    }
    // What a provider no longer offers is forgotten.
    assert!(lock(&stage.shared.offers).is_empty());
    stage.close();
}

#[test]
fn workers_deliver_patches_that_the_lead_applies() {
    let helper = worker(
        r#"echo built > made.txt; echo changed > a.txt; pwd > "$HOME_DIR/cwd""#,
        "built it",
    );
    let stage = Stage::new(&claude(HOLD, "ok"), &helper);
    stage.prompt("go");
    let mut lead = stage.client("lead");
    let offers = lead.call("list_models", json!({})).unwrap();
    assert!(
        offers.contains(r#""model":"antigravity:gemini-4-neon""#)
            && offers.contains("not installed"),
        "{offers}"
    );
    let id = delegate(&mut lead, "helper");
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
    let stage = Stage::new(&claude(HOLD, "ok"), &worker("echo theirs > a.txt", "x"));
    stage.prompt("go");
    let mut lead = stage.client("lead");
    let id = delegate(&mut lead, "claude helper");
    wait(&mut lead, json!({}));
    fs::write(stage.shared.paths.project.join("a.txt"), "ours\n").unwrap();
    let error = lead.call("task_apply", json!({"task_id": id})).unwrap_err();
    assert!(error.contains("branch `kd/"), "{error}");
    release(&stage);
    stage.finished();
    let session = lock(&stage.shared.session).clone();
    // The next kd on this session starts numbering after the work that is still on that branch.
    let root = stage.close();
    let stage = Stage::in_root(root, "", "", Some(session));
    assert_eq!(stage.shared.next_lane.load(Ordering::SeqCst), 2);
    stage.close();
}

#[test]
fn finished_workers_wake_the_lead() {
    // The model ends its turn right after delegating. The engine waits and calls it again.
    let lead = claude(&format!(r#"[ -e "$HOME_DIR/go" ] || {{ {HOLD}; }}"#), "ok");
    let stage = Stage::new(&lead, &worker("sleep 0.3", "late result"));
    stage.prompt("go");
    delegate(&mut stage.client("lead"), "claude:helper");
    release(&stage);
    assert_eq!(stage.finished(), None);
    let prompts = stage.read("claude-prompts");
    assert_eq!(prompts.lines().count(), 2, "{prompts}");
    assert!(prompts.contains("late result"));
    assert!(stage.read("worker-prompt").contains("do it"));
    stage.close();
}

#[test]
fn workers_queue_fail_and_stop() {
    let stage = Stage::new(
        &claude("read -r interrupt", "ok"),
        &worker(r#"echo half > made.txt; read -r interrupt"#, "never"),
    );
    lock(&stage.shared.config).max_parallel = 1;
    stage.prompt("go");
    let mut lead = stage.client("lead");
    for (arguments, part) in [
        (
            json!({"model": "llama", "title": "x", "task": "x"}),
            "no model like `llama`",
        ),
        (
            json!({"model": "helper", "title": " ", "task": "x"}),
            "`title` is required",
        ),
        (
            json!({"model": "kiro", "title": "x", "task": "x"}),
            "not installed",
        ),
    ] {
        let error = lead.call("delegate_task", arguments).unwrap_err();
        assert!(error.contains(part), "{error}");
    }
    let (first, second) = (
        delegate(&mut lead, "claude helper"),
        delegate(&mut lead, "claude helper"),
    );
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
    stage.notice("Still working");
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
            json!({"model": "helper", "title": "x", "task": "x"})
        )
        .unwrap_err()
        .contains("stopped")
    );
    stage.close();
}

fn task_status(task: &workers::Task) -> Value {
    task.view()["status"].clone()
}

#[test]
fn failed_workers_say_why_and_keep_partial_work() {
    let body = r#"read -r prompt; echo half > made.txt; echo '{"type":"result","is_error":true,"result":"no quota"}'"#;
    let stage = Stage::new(&claude(HOLD, "ok"), body);
    stage.prompt("go");
    let mut lead = stage.client("lead");
    delegate(&mut lead, "claude helper");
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
fn generated_images_land_in_the_project() {
    let stage = Stage::new("", "");
    let image = stage.root.path().join("cat.png");
    fs::write(&image, "png").unwrap();
    let kept = stage.shared.keep_images(&[image], "t1");
    assert!(kept[0].ends_with(".kd/assets/t1/cat.png") && kept[0].exists());
    fs::remove_dir_all(stage.shared.paths.project.join(".kd")).unwrap();
    // A hostile `.kd` link is not followed.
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
    let stage = Stage::in_root(root, &claude("", "ok"), "", None);
    stage.act(UiAction::SetModel("boss".into()));
    let mut helper = stage.client("worker");
    assert!(
        helper
            .call("list_skills", json!({}))
            .unwrap()
            .contains("ship")
    );
    assert!(
        helper
            .call("use_skill", json!({"name": "ship"}))
            .unwrap()
            .contains("Run the release.")
    );
    assert!(
        helper
            .call("use_skill", json!({"name": "x"}))
            .unwrap_err()
            .contains("list_skills")
    );
    assert!(
        helper
            .call("delegate_task", json!({}))
            .unwrap_err()
            .contains("no tool")
    );
    helper.send("tools/list", json!({}));
    assert_eq!(
        helper.read()["result"]["tools"].as_array().unwrap().len(),
        2
    );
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
    let stage = Stage::new(&claude("", "ok"), "");
    for (what, part) in [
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
    let stage = Stage::new(&flaky, "");
    stage.prompt("a");
    assert!(stage.finished().unwrap().contains("bad"));
    stage.prompt("b");
    assert_eq!(stage.finished(), None);
    stage.close();
}

#[test]
fn two_vendors_work_one_session_at_the_same_time() {
    // Each finishes only after the other one started.
    let meet = |mine: &str, other: &str| {
        format!(
            r#"touch "$HOME_DIR/{mine}"; echo x > {mine}.rs; i=0; while [ ! -e "$HOME_DIR/{other}" ] && [ $i -lt 400 ]; do sleep 0.05; i=$((i+1)); done"#
        )
    };
    let stage = Stage::new(
        &claude(HOLD, "ok"),
        &worker(&meet("one", "two"), "first part"),
    );
    stage.install("agy", &acp(&meet("two", "one"), "second part"));
    stage.prompt("you are the orchestrator");
    let mut lead = stage.client("lead");
    let tasks = [
        (delegate(&mut lead, "helper"), "first part", "one.rs"),
        (delegate(&mut lead, "gemini neon"), "second part", "two.rs"),
    ];
    for (id, report, file) in tasks {
        let task = wait(&mut lead, json!({"task_ids": [id]}))["tasks"][0].clone();
        assert_eq!(
            (&task["status"], &task["report"]),
            (&json!("done"), &json!(report)),
            "{task}"
        );
        assert!(task["changes"].as_str().unwrap().contains(file));
        lead.call("task_apply", json!({"task_id": id})).unwrap();
        assert!(stage.shared.paths.project.join(file).exists());
    }
    release(&stage);
    assert_eq!(stage.finished(), None);
    stage.close();
}
