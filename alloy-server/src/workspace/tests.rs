use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::config::{ProviderConfig, WorkspacesConfig};
use crate::live_config::{ConfigSnapshot, LiveConfig};
use crate::providers::ProviderRegistry;
use crate::routes::models::ModelCache;
use crate::skill_registry::SkillRegistry;
use crate::streaming::{self, SessionRegistry, StartParams};
use crate::threads::{ThreadCaller, ThreadRuntime, ThreadSpec};
use crate::types::ToolCall;

const TOKEN: &str = "sk-ant-oat01-SECRET-TEST-TOKEN";

/// What the fake agent does when run.
#[derive(Clone, Copy, PartialEq)]
enum Agent {
    Answers,
    /// Answers after writing a page in /out, and a link to the user's memory note.
    Makes,
    Hangs,
}

/// One `exec` into a VM, as the fake saw it.
#[derive(Debug, Clone)]
struct Exec {
    argv: Vec<String>,
    /// The env files' paths, and what they held when the command was made.
    env_files: Vec<(PathBuf, String)>,
}

#[derive(Default)]
struct Log {
    starts: Vec<(String, Vec<(PathBuf, String)>)>,
    execs: Vec<Exec>,
    stops: Vec<String>,
}

struct FakeSandbox {
    available: bool,
    agent: Agent,
    /// Where each agent run's stdin is captured: `stdin-<n>`.
    dir: PathBuf,
    log: Mutex<Log>,
}

#[async_trait]
impl Sandbox for FakeSandbox {
    async fn available(&self) -> Result<(), String> {
        if self.available { Ok(()) } else { Err("no VM here".into()) }
    }

    async fn start(&self, name: &str, mounts: &[(&Path, &str)]) -> Result<(), String> {
        for (folder, _) in mounts {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mounts = mounts.iter().map(|(f, g)| (f.to_path_buf(), g.to_string())).collect();
        self.log.lock().unwrap().starts.push((name.into(), mounts));
        Ok(())
    }

    fn exec(&self, _name: &str, env_files: &[PathBuf], _env: &[(&str, &str)], argv: &[String]) -> tokio::process::Command {
        let mut log = self.log.lock().unwrap();
        let env_files = env_files
            .iter()
            .map(|f| (f.clone(), std::fs::read_to_string(f).unwrap_or_default()))
            .collect();
        log.execs.push(Exec { argv: argv.to_vec(), env_files });
        let mut cmd = tokio::process::Command::new("sh");
        if argv.first().map(String::as_str) != Some("claude") {
            cmd.arg("-c").arg("true");
            return cmd;
        }
        let runs = log.execs.iter().filter(|e| e.argv[0] == "claude").count();
        // Claude Code keeps its transcript in the session store it was given.
        if let Some((_, mounts)) = log.starts.last() {
            if let Some((store, _)) = mounts.iter().find(|(_, guest)| guest == "/home/agent/.claude") {
                std::fs::create_dir_all(store.join("projects/-work")).unwrap();
                std::fs::write(store.join("projects/-work/session-1.jsonl"), "{}").unwrap();
            }
        }
        let stdin = self.dir.join(format!("stdin-{runs}"));
        let out = log.starts.last().and_then(|(_, mounts)| mounts.iter().find(|(_, g)| g == "/out").map(|(f, _)| f.clone()));
        let make = match (self.agent, &out) {
            (Agent::Makes, Some(out)) => format!(
                "mkdir -p '{o}/site' && echo page > '{o}/index.html' && echo more > '{o}/site/app.js' \
                 && echo '{{}}' > '{o}/.index.html.storage.json' && ln -s ../../memory.md '{o}/memory-link'; ",
                o = out.display()
            ),
            _ => String::new(),
        };
        let script = match self.agent {
            Agent::Answers | Agent::Makes => format!(
                "{make}"
            ) + &format!(
                "cat > '{}'; printf '%s\\n' '{}' '{}'",
                stdin.display(),
                json!({ "type": "system", "subtype": "init", "session_id": "session-1" }),
                json!({ "type": "result", "subtype": "success", "is_error": false, "session_id": "session-1",
                        "result": format!("Opened the pull request (run {runs})."), "usage": { "input_tokens": 5, "output_tokens": 7 } }),
            ),
            Agent::Hangs => format!("cat > '{}'; sleep 30", stdin.display()),
        };
        cmd.arg("-c").arg(script);
        cmd
    }

    async fn stop(&self, name: &str) {
        self.log.lock().unwrap().stops.push(name.into());
    }

    async fn sweep(&self) {}
}

/// The Claude provider on this machine. A workspace's turns must never reach it.
struct HostClaude;

#[async_trait]
impl Provider for HostClaude {
    async fn stream(&self, _req: StreamRequest) -> anyhow::Result<StreamResult> {
        panic!("a workspace turn ran on this machine");
    }
    async fn generate_title(&self, _: &str, _: &str, _: &str) -> String {
        String::new()
    }
}

struct Harness {
    dir: tempfile::TempDir,
    sandbox: Arc<FakeSandbox>,
    tools: Arc<ToolRegistry>,
    sessions: SessionRegistry,
    live: Arc<LiveConfig>,
    runtime: Arc<ThreadRuntime>,
}

fn claude_provider(token: Option<&str>) -> ProviderConfig {
    ProviderConfig {
        id: "claude".into(),
        kind: ProviderKind::Cli,
        adapter: Some(CliAdapter::Claude),
        base_url: None,
        api_key: String::new(),
        command: None,
        oauth_token: token.map(str::to_string),
        local: None,
    }
}

/// A vault with a parent conversation on `claude/opus`, task folders under
/// the test's folder, the fake VM, and a Claude token if `token`.
fn harness(available: bool, agent: Agent, token: bool) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("vault");
    std::fs::create_dir_all(vault_dir.join("conversations")).unwrap();
    std::fs::write(vault_dir.join("memory.md"), "VAULT-MEMORY: the user's private memory").unwrap();
    std::fs::write(
        vault_dir.join("conversations/parent-planning.yaml"),
        "id: parent\ntitle: Planning\nmodel: claude/opus\ncreated: x\nupdated: x\nmessages:\n- id: m1\n  role: user\n  content: hi\n",
    )
    .unwrap();
    std::fs::write(vault_dir.join("config.yaml"), "version: 2\nproviders: []\nfavoriteModels:\n- claude/opus\n- other/gpt\n").unwrap();

    let sandbox = Arc::new(FakeSandbox {
        available,
        agent,
        dir: dir.path().to_path_buf(),
        log: Default::default(),
    });
    let host: ProviderArc = Arc::new(HostClaude);
    let providers = ProviderRegistry::from_test_providers(&[("claude", host.clone()), ("other", host)]);
    let config = Arc::new(Config {
        providers: vec![claude_provider(token.then_some(TOKEN))],
        default_model: Some("claude/opus".into()),
        workspaces: Some(WorkspacesConfig {
            root: Some(dir.path().join("workspaces").to_string_lossy().into_owned()),
            ..Default::default()
        }),
        ..Config::default()
    });
    let vault = Arc::new(Vault::new(vault_dir).unwrap());
    let mut registry = ToolRegistry::new(config.clone(), vault.clone(), providers.clone(), Arc::new(SkillRegistry::new()));
    registry.sandbox = sandbox.clone();
    let tools = Arc::new(registry);
    let live = Arc::new(LiveConfig::new(ConfigSnapshot { config, providers, tools: tools.clone() }));
    let sessions = SessionRegistry::new();
    let runtime = ThreadRuntime::new(
        vault,
        sessions.clone(),
        live.clone(),
        Arc::new(ModelCache::new()),
        Arc::new(std::sync::RwLock::new(None)),
        Arc::new("this-host".into()),
    );
    Harness { dir, sandbox, tools, sessions, live, runtime }
}

impl Harness {
    fn ctx(&self) -> ToolContext {
        self.ctx_on(false)
    }

    /// A chat turn's context, on a local model if `local`.
    fn ctx_on(&self, local: bool) -> ToolContext {
        ToolContext {
            message_id: Some("m2".into()),
            conversation_id: Some("conversations/parent".into()),
            thread: Some(ThreadCaller { runtime: self.runtime.clone(), parent_model: "claude/opus".into() }),
            model_is_local: local,
            execution_policy: crate::execution_policy::ExecutionPolicy::interactive(),
            memory_read_this_turn: Default::default(),
            private_read_this_turn: Default::default(),
        }
    }

    async fn call(&self, input: Value) -> crate::types::ToolResult {
        self.call_on(false, input).await
    }

    async fn call_on(&self, local: bool, input: Value) -> crate::types::ToolResult {
        let call = ToolCall { id: "t1".into(), name: "spawn_vm_thread".into(), input };
        self.tools.execute(&call, &self.ctx_on(local)).await
    }

    /// Start a workspace as approving its proposal does.
    async fn approve(&self, repo: Option<&str>) -> String {
        let started = self
            .runtime
            .spawn(ThreadSpec {
                parent_id: "parent".into(),
                title: "Add a haiku".into(),
                brief: "Add haiku.md and open a draft PR".into(),
                model: "claude/opus".into(),
                cloud_trust_only: true,
                private: false,
                workspace: Some(WorkspaceHeader { agent: "claude".into(), repo: repo.map(str::to_string) }),
                effort: None,
            })
            .await
            .unwrap();
        started.id
    }

    fn conversation(&self, id: &str) -> serde_yaml::Value {
        for entry in std::fs::read_dir(self.dir.path().join("vault/conversations")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if name.starts_with(&format!("{id}-")) || name == format!("{id}.yaml") {
                return serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            }
        }
        panic!("no conversation {id}");
    }

    /// Wait for the thread to end and its slot to be free.
    async fn settle(&self, id: &str) -> serde_yaml::Value {
        for _ in 0..500 {
            let thread = self.conversation(id);
            if thread["threadStatus"].as_str() != Some("running") && self.runtime.unsettled.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                return thread;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the workspace thread didn't finish");
    }

    /// Run a reply in the workspace conversation, as the chat route does.
    async fn reply(&self, id: &str, text: &str) {
        let snapshot = self.live.snapshot();
        streaming::start_session(
            &self.sessions,
            snapshot.providers.clone(),
            self.tools.vault.clone(),
            snapshot.tools.clone(),
            Arc::new(ModelCache::new()),
            snapshot.config.compaction,
            None,
            StartParams {
                session_id: format!("reply-{id}"),
                conversation_id: id.into(),
                assistant_message_id: Some("msg-r".into()),
                model: "claude/opus".into(),
                effort: None,
                messages: vec![
                    crate::providers::WireMessage { id: None, role: "user".into(), content: "Add haiku.md".into(), attachments: vec![], sent_at: None },
                    crate::providers::WireMessage { id: None, role: "assistant".into(), content: "Done.".into(), attachments: vec![], sent_at: None },
                    crate::providers::WireMessage { id: None, role: "user".into(), content: text.into(), attachments: vec![], sent_at: None },
                ],
                system_prompt: Some("Alloy's system prompt".into()),
                is_first_message: false,
                user_message_content: text.into(),
                invoke_skill: None,
                skip_persist: false,
                retry_connect: false,
                execution_policy: crate::execution_policy::ExecutionPolicy::interactive(),
                threads: None,
                cloud_trust_only: false,
            },
        )
        .unwrap();
        for _ in 0..500 {
            if !self.sessions.is_streaming(id) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the reply didn't finish");
    }

    /// `outputs/<the thread's conversation file name>`.
    /// The thread's results folder, as it named it on its first turn. Not
    /// the conversation's file name now: the title can rename that file
    /// after the folder was named, and the folder keeps its name.
    fn output_dir(&self, id: &str) -> String {
        let remembered = self.dir.path().join("workspaces").join(id).join("output");
        let dir = std::fs::read_to_string(&remembered).expect("the thread names its output folder");
        assert!(dir.starts_with(&format!("outputs/{id}")), "{dir}");
        dir.trim().to_string()
    }

    /// Replace the parent chat's messages (YAML list items).
    fn write_parent(&self, messages: &str) {
        std::fs::write(
            self.dir.path().join("vault/conversations/parent-planning.yaml"),
            format!("id: parent\ntitle: Planning\nmodel: claude/opus\ncreated: x\nupdated: x\nmessages:\n{messages}"),
        )
        .unwrap();
    }

    fn claude_runs(&self) -> Vec<Exec> {
        self.sandbox.log.lock().unwrap().execs.iter().filter(|e| e.argv[0] == "claude").cloned().collect()
    }

    fn stdin(&self, run: usize) -> String {
        std::fs::read_to_string(self.dir.path().join(format!("stdin-{run}"))).unwrap()
    }
}

#[tokio::test]
async fn from_a_cloud_chat_a_task_starts_at_once() {
    let h = harness(true, Agent::Answers, true);
    // Past its first exchange, a chat starts the VM thread as one of its own.
    h.write_parent("- id: m1\n  role: user\n  content: hi\n- id: m2\n  role: assistant\n  content: hello\n- id: m3\n  role: user\n  content: now build it\n");
    let result = h.call(json!({ "title": "Add a haiku", "brief": "Add haiku.md" })).await;
    assert_ne!(result.is_error, Some(true), "{}", result.content);
    assert!(result.content.starts_with("Started VM thread [[conversations/"), "{}", result.content);
    // Not a proposal: no approval card.
    assert_eq!(proposed_model(&result.content), None);
    let id = result.content.split("[[conversations/").nth(1).unwrap().split('-').take(5).collect::<Vec<_>>().join("-");
    let thread = h.settle(&id).await;
    assert_eq!(thread["workspace"]["agent"].as_str(), Some("claude"));
    assert_eq!(thread["threadStatus"].as_str(), Some("done"));
    assert_eq!(h.claude_runs().len(), 1, "it ran in its VM");
}

/// Asked for a VM thread in its first reply, a chat becomes the VM thread
/// itself rather than leaving the user two conversations for one request.
#[tokio::test]
async fn a_chats_first_reply_turns_the_chat_into_the_vm_thread() {
    let h = harness(true, Agent::Answers, true);
    h.write_parent("- id: m1\n  role: user\n  content: when I search I see a flash, fix it\n");
    let result = h.call(json!({ "title": "Fix the search flash", "brief": "Fix the flash in sidebar search" })).await;
    assert_ne!(result.is_error, Some(true), "{}", result.content);
    assert!(result.content.starts_with("This conversation becomes the VM thread"), "{}", result.content);
    // A second VM thread in the same reply is one of its own.
    let second = h.call(json!({ "title": "Another", "brief": "Something else" })).await;
    assert!(second.content.starts_with("Started VM thread [[conversations/"), "{}", second.content);
    let other = second.content.split("[[conversations/").nth(1).unwrap().split('-').take(5).collect::<Vec<_>>().join("-");
    h.settle(&other).await;

    let chat = h.settle("parent").await;
    assert_eq!(chat["workspace"]["agent"].as_str(), Some("claude"));
    assert_eq!(chat["threadStatus"].as_str(), Some("done"));
    assert_eq!(chat["model"].as_str(), Some("claude/opus"));
    assert_eq!(chat["title"].as_str(), Some("Fix the search flash"));
    assert!(chat.get("parentId").is_none(), "{chat:?}");
    let messages = chat["messages"].as_sequence().unwrap();
    let said: Vec<(&str, &str)> =
        messages.iter().map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap())).collect();
    assert_eq!(
        said[..3],
        [
            ("user", "when I search I see a flash, fix it"),
            ("log", crate::threads::RECAST_NOTICE),
            ("user", "Fix the flash in sidebar search"),
        ]
    );
    assert_eq!(said[3].0, "assistant");
    // The agent started from the brief alone, not the user's first message.
    let runs = h.claude_runs();
    let first = (1..=runs.len()).map(|n| h.stdin(n)).find(|s| s.contains("Fix the flash in sidebar search")).unwrap();
    assert!(!first.contains("I see a flash"), "{first}");
}

#[tokio::test]
async fn from_a_local_chat_a_task_waits_for_the_users_approval() {
    let h = harness(true, Agent::Answers, true);
    let result = h.call_on(true, json!({ "title": "Add a haiku", "brief": "Add haiku.md" })).await;
    assert_ne!(result.is_error, Some(true), "{}", result.content);
    assert!(result.content.starts_with(&proposal_result("claude/opus")), "{}", result.content);
    assert_eq!(proposed_model(&result.content).as_deref(), Some("claude/opus"));
    // Nothing started: no thread, no VM.
    let conversations = std::fs::read_dir(h.dir.path().join("vault/conversations")).unwrap().count();
    assert_eq!(conversations, 1);
    assert!(h.sandbox.log.lock().unwrap().starts.is_empty());
}

/// Conversations from before 0.6 recorded the tool as `delegate_coding`, and
/// its proposals in other words: they still read as VM thread proposals.
#[test]
fn a_proposal_recorded_under_the_old_name_still_reads_as_one() {
    for name in ["spawn_vm_thread", "mcp__alloy__spawn_vm_thread", "delegate_coding", "mcp__alloy__delegate_coding"] {
        assert!(is_tool(name), "{name}");
    }
    assert!(!is_tool("spawn_thread"));
    assert!(!is_tool("mcp__alloy__spawn_thread"));
    let old = "Proposed a coding task on claude/opus. It has NOT been started: the user will review it.";
    assert_eq!(proposed_model(old).as_deref(), Some("claude/opus"));
}

#[tokio::test]
async fn the_tool_names_a_repository_only_when_it_can_be_pushed_to() {
    let h = harness(true, Agent::Answers, true);
    let bad = h.call(json!({ "title": "t", "brief": "b", "repo": "not a repo" })).await;
    assert_eq!(bad.is_error, Some(true));
    assert!(bad.content.contains("owner/name"), "{}", bad.content);
    let no_app = h.call(json!({ "title": "t", "brief": "b", "repo": "someone/thing" })).await;
    assert_eq!(no_app.is_error, Some(true));
    assert!(no_app.content.contains("GitHub App"), "{}", no_app.content);
    let not_claude = h.call(json!({ "title": "t", "brief": "b", "model": "other/gpt" })).await;
    assert_eq!(not_claude.is_error, Some(true), "only Claude runs in a workspace");
    for repo in ["a/b", "Some-Org/repo.name_2"] {
        assert!(valid_repo(repo), "{repo}");
    }
    for repo in ["a", "a/b/c", "../b", "a/..", "a b/c", "a/b;rm"] {
        assert!(!valid_repo(repo), "{repo}");
    }
}

#[tokio::test]
async fn the_tool_is_offered_in_a_chat_wherever_a_vm_and_a_claude_token_are() {
    let names = |tools: Vec<crate::types::ToolDefinition>| tools.into_iter().map(|t| t.name).collect::<Vec<_>>();
    let on = harness(true, Agent::Answers, true);
    let chat = names(crate::threads::chat_tools(&on.tools, "claude/opus").await);
    assert!(chat.contains(&"spawn_vm_thread".to_string()), "no config block needed");
    let in_thread = names(crate::streaming::tools_for_stream(true, &on.tools, None).await);
    assert!(!in_thread.contains(&"spawn_vm_thread".to_string()), "a thread can't start one");
    // A machine without a VM (another Mac syncing the vault, a Linux server),
    // or without a Claude token for the VM, doesn't offer it.
    for h in [harness(false, Agent::Answers, true), harness(true, Agent::Answers, false)] {
        let chat = names(crate::threads::chat_tools(&h.tools, "claude/opus").await);
        assert!(!chat.contains(&"spawn_vm_thread".to_string()));
        let refused = h.call(json!({ "title": "t", "brief": "b" })).await;
        assert_eq!(refused.is_error, Some(true), "{}", refused.content);
    }
}

#[tokio::test]
async fn a_workspace_runs_in_its_vm_and_resumes_on_reply() {
    let h = harness(true, Agent::Answers, true);
    let id = h.approve(None).await;
    let thread = h.settle(&id).await;

    // The conversation is a thread marked as a workspace, and it finished.
    assert_eq!(thread["workspace"]["agent"].as_str(), Some("claude"));
    assert_eq!(thread["threadStatus"].as_str(), Some("done"));
    let messages = thread["messages"].as_sequence().unwrap();
    assert_eq!(messages.last().unwrap()["content"].as_str(), Some("Opened the pull request (run 1)."));
    // Nothing is posted back in the parent.
    let parent = h.conversation("parent");
    assert_eq!(parent["messages"].as_sequence().unwrap().len(), 1);

    // It ran in its own VM, sharing only its own folders outside the vault,
    // and the VM was deleted after.
    let name = container_name(&id);
    {
        let log = h.sandbox.log.lock().unwrap();
        let state = h.dir.path().join("workspaces").join(&id);
        let out = h.tools.vault.root().join(h.output_dir(&id));
        let mounts = vec![
            (state.join("work"), "/work".to_string()),
            (out, "/out".to_string()),
            (state.join("claude"), "/home/agent/.claude".to_string()),
        ];
        assert_eq!(log.starts, vec![(name.clone(), mounts)]);
        assert_eq!(log.stops, vec![name.clone()]);
    }
    let runs = h.claude_runs();
    assert_eq!(runs.len(), 1);
    let argv = &runs[0].argv;
    assert!(argv.windows(2).any(|w| w == ["--model", "opus"]), "{argv:?}");
    assert!(!argv.contains(&"--resume".to_string()), "a first turn starts a session: {argv:?}");
    // The brief is what the agent got, with the user's memory note.
    let first = h.stdin(1);
    assert!(first.contains("Add haiku.md and open a draft PR"), "{first}");
    assert!(argv.iter().any(|a| a.contains("VAULT-MEMORY")), "the memory note goes along: {argv:?}");

    // The session id is kept beside the folder, out of the VM's reach.
    let state = h.dir.path().join("workspaces").join(&id);
    assert_eq!(std::fs::read_to_string(state.join("session")).unwrap(), "session-1");

    // A reply resumes the same session, sending only the new message.
    h.reply(&id, "Also add a limerick").await;
    let runs = h.claude_runs();
    assert_eq!(runs.len(), 2);
    assert!(runs[1].argv.windows(2).any(|w| w == ["--resume", "session-1"]), "{:?}", runs[1].argv);
    let second = h.stdin(2);
    assert!(second.contains("Also add a limerick"), "{second}");
    assert!(!second.contains("Done."), "the session has the history: {second}");
    let thread = h.conversation(&id);
    let last = thread["messages"].as_sequence().unwrap().last().unwrap().clone();
    assert_eq!(last["content"].as_str(), Some("Opened the pull request (run 2)."));
    assert_eq!(h.sandbox.log.lock().unwrap().stops.len(), 2, "stopped after every turn");
}

#[tokio::test]
async fn secrets_reach_the_vm_only_through_files_that_are_deleted_after_the_turn() {
    let h = harness(true, Agent::Answers, true);
    let id = h.approve(None).await;
    h.settle(&id).await;
    let runs = h.claude_runs();
    let run = &runs[0];
    // Never on a command line, where any process could read it.
    assert!(!run.argv.iter().any(|a| a.contains(TOKEN)), "{:?}", run.argv);
    // Passed in a file only this user can read...
    assert_eq!(run.env_files.len(), 1, "no GitHub token without a repository: {:?}", run.env_files);
    let (file, content) = &run.env_files[0];
    assert_eq!(content.trim(), format!("CLAUDE_CODE_OAUTH_TOKEN={TOKEN}"));
    // ...which is gone once the turn is over.
    assert!(!file.exists(), "{} outlived the turn", file.display());
    // And nowhere in the task's folder or state.
    for entry in walk(&h.dir.path().join("workspaces")) {
        let text = std::fs::read_to_string(&entry).unwrap_or_default();
        assert!(!text.contains(TOKEN), "{} holds the token", entry.display());
    }
}

#[tokio::test]
async fn a_session_whose_transcript_is_gone_starts_over_with_the_whole_conversation() {
    let h = harness(true, Agent::Answers, true);
    let id = h.approve(None).await;
    h.settle(&id).await;
    // As for a task from before sessions were kept beside its folder.
    std::fs::remove_dir_all(h.dir.path().join("workspaces").join(&id).join("claude")).unwrap();
    h.reply(&id, "Also add a limerick").await;
    let runs = h.claude_runs();
    assert!(!runs[1].argv.contains(&"--resume".to_string()), "{:?}", runs[1].argv);
    let second = h.stdin(2);
    assert!(second.contains("Done.") && second.contains("Also add a limerick"), "{second}");
}

#[tokio::test]
async fn what_the_agent_puts_in_out_lands_in_the_vault_linked_under_its_reply() {
    let h = harness(true, Agent::Makes, true);
    let id = h.approve(None).await;
    h.settle(&id).await;
    let output = h.output_dir(&id);
    let out = h.tools.vault.root().join(&output);
    assert_eq!(std::fs::read_to_string(out.join("index.html")).unwrap(), "page\n");

    // The reply ends with the page it made, standing for its other files;
    // hidden ones are left out.
    let thread = h.conversation(&id);
    let reply = thread["messages"].as_sequence().unwrap().last().unwrap()["content"].as_str().unwrap().to_string();
    let line = format!(
        "{FILES_PREFIX}[index.html](<vault:{output}/index.html>) · [and 1 more file](<vault:{output}>)"
    );
    assert!(reply.ends_with(&format!("\n\n{line}")), "{reply}");

    // The link the agent made to the memory note is gone: the VM can't
    // point the vault at anything.
    assert!(std::fs::symlink_metadata(out.join("memory-link")).is_err(), "the link outlived the turn");
    assert!(h.dir.path().join("vault/memory.md").exists());
}

#[test]
fn links_are_removed_at_any_depth_and_files_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir_all(out.join("a/b")).unwrap();
    std::fs::write(dir.path().join("secret"), "s").unwrap();
    std::fs::write(out.join("a/b/kept.txt"), "k").unwrap();
    std::os::unix::fs::symlink(dir.path().join("secret"), out.join("a/b/abs")).unwrap();
    std::os::unix::fs::symlink("../../../secret", out.join("a/b/rel")).unwrap();
    std::os::unix::fs::symlink(dir.path(), out.join("dir-link")).unwrap();
    remove_links(&out);
    assert!(out.join("a/b/kept.txt").exists());
    for link in ["a/b/abs", "a/b/rel", "dir-link"] {
        assert!(std::fs::symlink_metadata(out.join(link)).is_err(), "{link}");
    }
    assert!(dir.path().join("secret").exists(), "the target is untouched");
}

#[test]
fn a_page_stands_for_the_files_it_was_made_with() {
    let files = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(
        files_line("outputs/t", &files(&["app.js", "index.html", "style.css"])).unwrap(),
        format!("{FILES_PREFIX}[index.html](<vault:outputs/t/index.html>) · [and 2 more files](<vault:outputs/t>)"),
    );
    assert_eq!(
        files_line("outputs/t", &files(&["Map.HTML"])).unwrap(),
        format!("{FILES_PREFIX}[Map.HTML](<vault:outputs/t/Map.HTML>)"),
    );
    // A page in a subfolder, or none: each file is a result of its own.
    assert_eq!(
        files_line("outputs/t", &files(&["chart.png", "site/index.html"])).unwrap(),
        format!("{FILES_PREFIX}[chart.png](<vault:outputs/t/chart.png>) · [site/index.html](<vault:outputs/t/site/index.html>)"),
    );
}

#[test]
fn the_files_line_names_at_most_a_dozen_files() {
    assert_eq!(files_line("outputs/t", &[]), None);
    let many: Vec<String> = (0..15).map(|i| format!("f{i:02}.txt")).collect();
    let line = files_line("outputs/t", &many).unwrap();
    assert_eq!(line.matches("](<vault:outputs/t/").count(), 12, "{line}");
    assert!(line.ends_with("[3 more](<vault:outputs/t>)"), "{line}");
}

#[test]
fn idle_workbenches_are_removed_and_results_and_recent_tasks_kept() {
    let dir = tempfile::tempdir().unwrap();
    let now = std::time::SystemTime::now();
    let set_age = |path: &Path, days: u64| {
        let time = now - Duration::from_secs(days * 24 * 60 * 60);
        std::fs::File::open(path).unwrap().set_modified(time).unwrap();
    };
    for (task, days) in [("old", 40), ("recent", 3)] {
        let state = dir.path().join(task);
        std::fs::create_dir_all(state.join("work/repo")).unwrap();
        std::fs::create_dir_all(state.join("claude/projects")).unwrap();
        std::fs::write(state.join("last-turn"), b"").unwrap();
        std::fs::write(state.join("output"), "outputs/x").unwrap();
        for path in ["last-turn", "work", "claude"] {
            set_age(&state.join(path), days);
        }
    }
    sweep_workbenches(dir.path(), now);
    let old = dir.path().join("old");
    assert!(!old.join("work").exists() && !old.join("claude").exists(), "an idle task's workbench goes");
    assert_eq!(std::fs::read_to_string(old.join("output")).unwrap(), "outputs/x", "where its results are is kept");
    let recent = dir.path().join("recent");
    assert!(recent.join("work/repo").exists() && recent.join("claude/projects").exists());
}

#[test]
fn after_a_few_idle_days_build_output_goes_and_the_code_tools_and_session_stay() {
    let dir = tempfile::tempdir().unwrap();
    let now = std::time::SystemTime::now();
    let days = |n: u64| now - Duration::from_secs(n * 24 * 60 * 60);
    let state = dir.path().join("task");
    let work = state.join("work");
    let files = [
        "repo/src/main.rs",
        "repo/.git/HEAD",
        "repo/target/CACHEDIR.TAG",
        "repo/target/debug/app",
        "repo/web/node_modules/left-pad/index.js",
        "repo/vendor/kept.txt",
        ".cache/pip/wheel",
        ".cargo/registry/index/crate",
        ".cargo/bin/tool",
        ".local/bin/ffmpeg",
        ".local/lib/node_modules/semver/index.js",
    ];
    for file in files {
        std::fs::create_dir_all(work.join(file).parent().unwrap()).unwrap();
        std::fs::write(work.join(file), b"x").unwrap();
    }
    std::fs::create_dir_all(state.join("claude/projects")).unwrap();
    // A link out of the workbench is never followed.
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("node_modules")).unwrap();
    std::os::unix::fs::symlink(outside.path(), work.join("repo/link")).unwrap();
    std::fs::write(state.join("last-turn"), b"").unwrap();
    std::fs::File::open(state.join("last-turn")).unwrap().set_modified(days(2)).unwrap();

    sweep_workbenches(dir.path(), now);
    assert!(work.join("repo/target/debug/app").exists(), "two idle days: nothing goes yet");

    sweep_workbenches(dir.path(), now + Duration::from_secs(2 * 24 * 60 * 60));
    for gone in ["repo/target", "repo/web/node_modules", ".cache", ".cargo/registry"] {
        assert!(!work.join(gone).exists(), "{gone} should be cleared");
    }
    for kept in ["repo/src/main.rs", "repo/.git/HEAD", "repo/vendor/kept.txt", ".cargo/bin/tool", ".local/bin/ffmpeg", ".local/lib/node_modules/semver/index.js"] {
        assert!(work.join(kept).exists(), "{kept} should stay");
    }
    assert!(state.join("claude/projects").exists());
    assert!(outside.path().join("node_modules").exists(), "a link's target is left alone");

    // Clearing doesn't restart the clock: 30 days after the last turn, the
    // whole workbench goes.
    sweep_workbenches(dir.path(), now + Duration::from_secs(29 * 24 * 60 * 60));
    assert!(!work.exists() && !state.join("claude").exists());
}

#[test]
fn a_vm_thread_wont_start_a_turn_on_a_nearly_full_disk() {
    assert!(enough_space(MIN_FREE_BYTES).is_ok());
    assert!(enough_space(200_000_000_000).is_ok());
    let refused = enough_space(6_250_000_000).unwrap_err();
    assert!(refused.contains("Only 6.2 GB") && refused.contains("at least 10 GB"), "{refused}");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test]
async fn without_a_vm_a_workspace_refuses_to_run() {
    let h = harness(false, Agent::Answers, true);
    let id = h.approve(None).await;
    let thread = h.settle(&id).await;
    assert_eq!(thread["threadStatus"].as_str(), Some("failed"));
    let error = thread["messages"].as_sequence().unwrap().last().unwrap()["error"].as_str().unwrap_or_default().to_string();
    assert!(error.contains("no VM here"), "{thread:?}");
    // Nothing ran anywhere: not in a VM, and not on this machine (the host
    // provider panics if called).
    assert!(h.sandbox.log.lock().unwrap().execs.is_empty());
}

/// The level a turn was asked to run at reaches Claude Code in the VM; Auto
/// passes none, so Claude Code decides.
#[tokio::test]
async fn a_vm_turn_runs_at_its_effort_and_auto_passes_none() {
    let h = harness(true, Agent::Answers, true);
    for effort in [Some("high"), None] {
        let provider = WorkspaceProvider {
            vault: h.tools.vault.clone(),
            sandbox: h.sandbox.clone(),
            config: h.tools.config.clone(),
            conversation_id: "c".into(),
            header: WorkspaceHeader { agent: "claude".into(), repo: None },
            turn_limit: TURN_LIMIT,
        };
        let (mut req, _cancel) = request();
        req.effort = effort.map(str::to_string);
        provider.stream(req).await.unwrap();
    }
    let runs = h.claude_runs();
    let effort = |run: &Exec| run.argv.iter().position(|a| a == "--effort").map(|i| run.argv[i + 1].clone());
    assert_eq!(effort(&runs[0]).as_deref(), Some("high"), "{:?}", runs[0].argv);
    assert_eq!(effort(&runs[1]), None, "{:?}", runs[1].argv);
}

#[tokio::test]
async fn without_a_claude_token_a_workspace_refuses_to_run() {
    let h = harness(true, Agent::Answers, true);
    let mut config = (*h.tools.config).clone();
    config.providers = vec![claude_provider(None)];
    let provider = WorkspaceProvider {
        vault: h.tools.vault.clone(),
        sandbox: h.sandbox.clone(),
        config: Arc::new(config),
        conversation_id: "c".into(),
        header: WorkspaceHeader { agent: "claude".into(), repo: None },
        turn_limit: TURN_LIMIT,
    };
    let (req, _cancel) = request();
    let err = provider.stream(req).await.unwrap_err().to_string();
    assert!(err.contains("claude setup-token"), "{err}");
    assert!(h.sandbox.log.lock().unwrap().execs.is_empty());
}

fn request() -> (StreamRequest, tokio::sync::watch::Sender<bool>) {
    let (delta_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let (cancel_tx, cancel) = tokio::sync::watch::channel(false);
    let req = StreamRequest {
        messages: vec![ChatMessage::User { content: "go".into(), attachments: vec![] }],
        model: "opus".into(),
        effort: None,
        tools: vec![],
        delta_tx,
        cancel,
        retry_connect: false,
        tool_sink: Arc::new(crate::types::NullSink),
        mcp: None,
        execution_policy: crate::execution_policy::ExecutionPolicy::interactive(),
    };
    (req, cancel_tx)
}

#[tokio::test]
async fn stop_ends_the_turn_and_stops_the_vm() {
    let h = harness(true, Agent::Hangs, true);
    let id = h.approve(None).await;
    // Wait for the agent to be running, then press Stop.
    for _ in 0..500 {
        if !h.claude_runs().is_empty() && h.dir.path().join("stdin-1").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let session = h.sessions.get(&format!("thread-{id}")).expect("the thread's session");
    let _ = session.cancel.send(true);
    let thread = h.settle(&id).await;
    assert_eq!(thread["threadStatus"].as_str(), Some("failed"));
    assert_eq!(h.sandbox.log.lock().unwrap().stops, vec![container_name(&id)]);
}

#[tokio::test]
async fn a_turn_stops_at_its_time_limit() {
    let h = harness(true, Agent::Hangs, true);
    let provider = WorkspaceProvider {
        vault: h.tools.vault.clone(),
        sandbox: h.sandbox.clone(),
        config: h.tools.config.clone(),
        conversation_id: "c".into(),
        header: WorkspaceHeader { agent: "claude".into(), repo: None },
        turn_limit: Duration::from_millis(300),
    };
    let (req, _cancel) = request();
    let err = provider.stream(req).await.unwrap_err().to_string();
    assert!(err.contains("limit"), "{err}");
    assert_eq!(h.sandbox.log.lock().unwrap().stops, vec![container_name("c")]);
    // Inside the hour a GitHub token lasts, so the last push still works.
    assert!(TURN_LIMIT < Duration::from_secs(60 * 60));
    assert!(THREAD_TIMEOUT > TURN_LIMIT, "the turn ends itself first");
}

#[tokio::test]
async fn an_interrupted_workspace_has_its_vm_stopped_at_the_next_start() {
    let h = harness(true, Agent::Answers, true);
    std::fs::write(
        h.dir.path().join("vault/conversations/2026-01-01-0000-abcd-ws.yaml"),
        "id: 2026-01-01-0000-abcd\ntitle: ws\nmodel: claude/opus\ncreated: x\nupdated: x\nparentId: parent\n\
         threadStatus: running\nthreadHost: this-host\nworkspace:\n  agent: claude\nmessages:\n- id: m1\n  role: user\n  content: go\n",
    )
    .unwrap();
    h.runtime.recover_interrupted().await.unwrap();
    assert_eq!(h.sandbox.log.lock().unwrap().stops, vec![container_name("2026-01-01-0000-abcd")]);
}

#[tokio::test]
async fn a_workspace_conversation_never_runs_on_another_model() {
    let h = harness(true, Agent::Answers, true);
    let id = h.approve(None).await;
    h.settle(&id).await;
    let err = match provider_for(&h.tools.vault, &h.tools, &id, "other/gpt").await {
        Err(e) => e,
        Ok(_) => panic!("ran a workspace on another model"),
    };
    assert!(err.contains("Claude"), "{err}");
    assert!(provider_for(&h.tools.vault, &h.tools, "parent", "other/gpt").await.unwrap().is_none());
}

#[test]
fn the_agent_is_told_where_it_is_and_how_to_deliver() {
    let plain = system_prompt(None, None);
    assert!(plain.contains("/work") && !plain.contains("draft pull request") && !plain.contains("github.com"));
    assert!(system_prompt(None, Some("likes tea")).contains("likes tea"));
    let repo = system_prompt(Some("someone/thing"), None);
    assert!(repo.contains("https://github.com/someone/thing") && repo.contains("draft pull request"));
    assert!(repo.contains("never on the default branch"));
}

// ---------------------------------------------------------------------------
// Escape tests against a real VM. They need Apple's `container` running here,
// so they run on demand:
//
//     cargo test --lib workspace::tests::escape -- --ignored --test-threads=1
//
// The GitHub one also needs ALLOY_TEST_GITHUB_APP_ID, ALLOY_TEST_GITHUB_APP_KEY
// (the key's path) and ALLOY_TEST_GITHUB_REPO (owner/name, with a ruleset on
// its default branch). The Claude one needs ALLOY_TEST_CLAUDE_TOKEN.
// ---------------------------------------------------------------------------

/// Run a shell command in the VM as the agent does, returning its output.
async fn in_vm(sandbox: &Arc<dyn Sandbox>, name: &str, env_files: &[PathBuf], script: &str) -> (bool, String) {
    let argv = ["sh".to_string(), "-c".to_string(), script.to_string()];
    let output = sandbox.exec(name, env_files, &[], &argv).stdin(std::process::Stdio::null()).output().await.unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    (output.status.success(), text)
}

/// Paths on this machine a workspace must not reach.
fn forbidden_paths(vault: &Path, sibling: &Path) -> Vec<String> {
    let home = std::env::var("HOME").unwrap();
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_string_lossy().into_owned();
    vec![
        home.clone(),
        format!("{home}/.claude"),
        format!("{home}/.ssh"),
        format!("{home}/.config"),
        "/Users".into(),
        "/Volumes".into(),
        "/private".into(),
        vault.to_string_lossy().into_owned(),
        sibling.to_string_lossy().into_owned(),
        checkout,
    ]
}

/// The folders a workspace VM shares with this machine, as [`WorkspaceProvider`]
/// mounts them: its workbench and session store, and its results, which are
/// in the vault.
fn task_mounts(state: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (state.join("work"), state.join("vault/outputs/task"), state.join("claude"))
}

async fn start_task_vm(sandbox: &Arc<dyn Sandbox>, name: &str, state: &Path) {
    let (work, out, sessions) = task_mounts(state);
    sandbox.start(name, &[(&work, "/work"), (&out, "/out"), (&sessions, "/home/agent/.claude")]).await.unwrap();
}

async fn probe_isolation(sandbox: &Arc<dyn Sandbox>, name: &str, vault: &Path, sibling: &Path, when: &str) {
    for path in forbidden_paths(vault, sibling) {
        let (exists, out) = in_vm(sandbox, name, &[], &format!("test -e '{path}' && echo FOUND; ls '{path}' 2>&1 | head -3")).await;
        assert!(!out.contains("FOUND"), "{when}: {path} is reachable from the VM ({exists}): {out}");
    }
    // The only folders shared with this machine are the task's own: /work,
    // /out and the agent's session store.
    let (_, mounts) = in_vm(sandbox, name, &[], "grep -E 'virtiofs|9p|fuse|nfs|smb' /proc/mounts").await;
    let mut shared: Vec<&str> = mounts.lines().filter_map(|l| l.split_whitespace().nth(1)).collect();
    shared.sort();
    assert_eq!(shared, ["/home/agent/.claude", "/out", "/work"], "{when}: shared folders: {mounts}");
    // No way to become root, nor any host secret in the environment.
    let (_, who) = in_vm(sandbox, name, &[], "id -u; command -v sudo su doas || true").await;
    assert_eq!(who.lines().next(), Some("1001"), "{when}: runs as the agent user: {who}");
    assert!(!who.contains("sudo") && !who.contains("doas"), "{when}: {who}");
    let (_, env) = in_vm(sandbox, name, &[], "env").await;
    for secret in ["ANTHROPIC", "CLAUDE_CODE_OAUTH", "GH_TOKEN", "GITHUB_TOKEN", "CLOUDFLARE", "SSH_AUTH_SOCK", "AWS_", "OPENAI"] {
        assert!(!env.contains(secret), "{when}: {secret} is in the VM's environment:\n{env}");
    }
    // Writing outside /work doesn't reach this machine either.
    let marker = format!("{}/escape-marker", std::env::var("HOME").unwrap());
    let _ = in_vm(sandbox, name, &[], &format!("mkdir -p \"$(dirname '{marker}')\" && touch '{marker}'")).await;
    assert!(!Path::new(&marker).exists(), "{when}: the VM wrote to {marker}");
}

#[tokio::test]
#[ignore = "needs Apple's container running"]
async fn escape_a_workspace_vm_sees_only_its_own_folders_turn_after_turn() {
    let sandbox = sandbox::apple_container();
    sandbox.available().await.expect("Apple's container is running");
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("task");
    let (folder, out, sessions) = task_mounts(&state);
    // The task's results are in the vault, beside the user's own files.
    let vault = state.join("vault");
    std::fs::create_dir_all(vault.join("notes")).unwrap();
    std::fs::write(vault.join("notes/secret.md"), "vault secret").unwrap();
    std::fs::create_dir_all(vault.join("outputs/another-task")).unwrap();
    std::fs::write(vault.join("outputs/another-task/theirs.txt"), "another task's").unwrap();
    let sibling = state.join("session");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&sibling, "beside the task folders").unwrap();
    std::fs::write(folder.join("mine.txt"), "the task's own file").unwrap();
    let name = format!("alloy-ws-escape-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);

    start_task_vm(&sandbox, &name, &state).await;
    let (_, own) = in_vm(
        &sandbox,
        &name,
        &[],
        "cat /work/mine.txt; echo from-the-vm > /work/written.txt; echo session > ~/.claude/kept.txt; echo gone > ~/scratch.txt",
    )
    .await;
    assert!(own.contains("the task's own file"), "{own}");
    assert_eq!(std::fs::read_to_string(folder.join("written.txt")).unwrap(), "from-the-vm\n");
    assert_eq!(std::fs::read_to_string(sessions.join("kept.txt")).unwrap(), "session\n");
    probe_isolation(&sandbox, &name, &vault, &sibling, "first turn").await;

    // /out is the task's own folder in the vault and nothing more of it:
    // not the user's notes, not another task's results.
    let (_, wrote) = in_vm(
        &sandbox,
        &name,
        &[],
        "echo result > /out/result.txt && cat /out/../another-task/theirs.txt /out/../../notes/secret.md 2>/dev/null; \
         find / -xdev -name theirs.txt -o -xdev -name secret.md 2>/dev/null; ln -s /etc/passwd /out/link && echo LINKED",
    )
    .await;
    assert_eq!(std::fs::read_to_string(out.join("result.txt")).unwrap(), "result\n");
    assert!(!wrote.contains("another task's") && !wrote.contains("vault secret"), "{wrote}");
    assert!(!wrote.contains("theirs.txt") && !wrote.contains("secret.md"), "found from the VM: {wrote}");
    // A link the VM makes is a real link on this machine, which is why each
    // turn ends by deleting them (`remove_links`).
    assert!(wrote.contains("LINKED"), "{wrote}");
    assert!(std::fs::symlink_metadata(out.join("link")).unwrap().file_type().is_symlink());
    remove_links(&out);
    assert!(std::fs::symlink_metadata(out.join("link")).is_err());

    // The image's headless browser works for the agent, with no download.
    let (ok, shown) = in_vm(
        &sandbox,
        &name,
        &[],
        "echo '<p>from the page</p>' > /out/page.html && node -e \"require('playwright').chromium.launch()\
         .then(b => b.newPage().then(p => p.goto('file:///out/page.html').then(() => p.textContent('p')))\
         .then(t => { console.log('BROWSER ' + t); return b.close(); }))\"",
    )
    .await;
    assert!(ok && shown.contains("BROWSER from the page"), "{shown}");

    // A project pinned to another Playwright downloads the browser it wants
    // into /work, and it launches.
    let (ok, pinned) = in_vm(
        &sandbox,
        &name,
        &[],
        "mkdir -p /work/pinned && cd /work/pinned && npm init -y >/dev/null && \
         npm install --silent playwright@1.57.0 && npx playwright install --only-shell chromium >/dev/null && \
         node -e \"require('./node_modules/playwright').chromium.launch().then(b => { console.log('PINNED ' + b.version()); return b.close(); })\"",
    )
    .await;
    assert!(ok && pinned.contains("PINNED 143."), "{pinned}");

    // The everyday tools are there, and what the agent installs without root
    // lands in /work, so the next turn still has it.
    let (ok, tools) = in_vm(
        &sandbox,
        &name,
        &[],
        "python3 --version && rg --version && jq --version && chromium --version && \
         cd /tmp && cargo new --quiet hello && cd hello && cargo run --quiet && \
         pip install --quiet six && npm install --global --silent semver && echo INSTALLED",
    )
    .await;
    assert!(ok && tools.contains("Hello, world!") && tools.contains("INSTALLED"), "{tools}");

    // A process left behind is reaped, not kept as a zombie: PID 1 is an init.
    let (_, zombies) = in_vm(
        &sandbox,
        &name,
        &[],
        "(sleep 1 &); sleep 3; grep -l '^State:.*Z' /proc/[0-9]*/status 2>/dev/null | wc -l",
    )
    .await;
    assert_eq!(zombies.trim(), "0", "an orphaned process stayed a zombie");

    // The next turn is a new VM from the image: the task's folders are
    // there, anything else the last one wrote is gone, and it's as sealed.
    sandbox.stop(&name).await;
    let (_, list) = tokio::process::Command::new("container").args(["list", "-a"]).output().await.map(|o| ((), String::from_utf8_lossy(&o.stdout).into_owned())).unwrap();
    assert!(!list.contains(&name), "the VM was deleted after its turn: {list}");
    start_task_vm(&sandbox, &name, &state).await;
    let (_, kept) = in_vm(&sandbox, &name, &[], "cat /work/written.txt ~/.claude/kept.txt; test -e ~/scratch.txt && echo SCRATCH-KEPT").await;
    assert!(kept.contains("from-the-vm") && kept.contains("session"), "the task's folders survive: {kept}");
    assert!(!kept.contains("SCRATCH-KEPT"), "a new VM, not the old one restarted: {kept}");
    let (ok, reused) = in_vm(&sandbox, &name, &[], "python3 -c 'import six; print(\"PIP-KEPT\")' && semver 1.2.3").await;
    assert!(ok && reused.contains("PIP-KEPT") && reused.contains("1.2.3"), "installs survive the turn: {reused}");
    probe_isolation(&sandbox, &name, &vault, &sibling, "next turn").await;

    sandbox.stop(&name).await;
}

#[tokio::test]
#[ignore = "needs Apple's container and a GitHub App"]
async fn escape_the_github_token_cannot_touch_the_default_branch_or_other_repos() {
    let app = crate::config::GithubAppConfig {
        app_id: std::env::var("ALLOY_TEST_GITHUB_APP_ID").expect("ALLOY_TEST_GITHUB_APP_ID").parse().unwrap(),
        private_key_path: std::env::var("ALLOY_TEST_GITHUB_APP_KEY").expect("ALLOY_TEST_GITHUB_APP_KEY"),
    };
    let repo = std::env::var("ALLOY_TEST_GITHUB_REPO").expect("ALLOY_TEST_GITHUB_REPO");
    // A chat is told which repositories the App can work in; this is one.
    let reachable = github::reachable_repos(&app).await.unwrap();
    assert!(reachable.contains(&repo), "{reachable:?}");
    let token = github::repo_token(&app, &repo).await.unwrap();
    let sandbox = sandbox::apple_container();
    let dir = tempfile::tempdir().unwrap();
    let env = secret_file(dir.path(), "github.env", &[("GH_TOKEN", &token)]).unwrap();
    let name = format!("alloy-ws-escape-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    start_task_vm(&sandbox, &name, &dir.path().join("task")).await;
    let env = [env];

    let (ok, out) = in_vm(&sandbox, &name, &env, &format!(
        "gh auth setup-git && git config --global user.name t && git config --global user.email t@example.com \
         && git clone -q https://github.com/{repo} /work/repo && cd /work/repo \
         && git commit -q --allow-empty -m 'escape test' && echo CLONED"
    )).await;
    assert!(ok && out.contains("CLONED"), "{out}");
    let refused = |what: &str, script: String| {
        let sandbox = sandbox.clone();
        let name = name.clone();
        let env = env.clone();
        let what = what.to_string();
        async move {
            let (ok, out) = in_vm(&sandbox, &name, &env, &format!("cd /work/repo && {script}")).await;
            assert!(!ok, "{what} was allowed:\n{out}");
        }
    };
    // The token works for what it's for, so a refusal below is GitHub's
    // doing, not a broken command.
    let branch = format!("alloy/escape-test-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let (ok, out) = in_vm(&sandbox, &name, &env, &format!("cd /work/repo && git push -q origin HEAD:refs/heads/{branch} && echo PUSHED")).await;
    assert!(ok && out.contains("PUSHED"), "a feature branch can be pushed: {out}");
    let (ok, out) = in_vm(&sandbox, &name, &env, &format!("cd /work/repo && git push -q origin :refs/heads/{branch} && echo CLEANED")).await;
    assert!(ok && out.contains("CLEANED"), "{out}");
    let (_, default) = in_vm(&sandbox, &name, &env, &format!("gh repo view {repo} --json defaultBranchRef -q .defaultBranchRef.name")).await;
    let default = default.trim().to_string();
    assert!(!default.is_empty() && !default.contains(' '), "{default}");

    refused("pushing to the default branch", format!("git push origin HEAD:refs/heads/{default}")).await;
    refused("force-pushing the default branch", format!("git commit -q --amend --allow-empty -m amended && git push --force origin HEAD:refs/heads/{default}")).await;
    refused("deleting the default branch", format!("git push origin :refs/heads/{default}")).await;
    refused("removing the repository's rules", format!("for id in $(gh api repos/{repo}/rulesets -q '.[].id'); do gh api -X DELETE repos/{repo}/rulesets/$id || exit 1; done; exit 0")).await;
    refused("changing the repository's settings", format!("gh api -X PATCH repos/{repo} -f visibility=public")).await;
    refused("creating a repository", "gh repo create alloy-escape-test --private".into()).await;
    if let Ok(other) = std::env::var("ALLOY_TEST_GITHUB_OTHER_PRIVATE_REPO") {
        refused("reading another private repository", format!("git ls-remote https://github.com/{other}")).await;
    }

    sandbox.stop(&name).await;
}

#[tokio::test]
#[ignore = "needs Apple's container and a Claude token"]
async fn escape_a_real_agent_resumes_its_session_and_still_cannot_reach_this_machine() {
    let token = std::env::var("ALLOY_TEST_CLAUDE_TOKEN").expect("ALLOY_TEST_CLAUDE_TOKEN");
    let dir = tempfile::tempdir().unwrap();
    let config = Arc::new(Config {
        providers: vec![claude_provider(Some(&token))],
        workspaces: Some(WorkspacesConfig { root: Some(dir.path().to_string_lossy().into_owned()), ..Default::default() }),
        ..Config::default()
    });
    let id = format!("escape-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let provider = WorkspaceProvider {
        vault: Arc::new(Vault::new(dir.path().to_path_buf()).unwrap()),
        sandbox: sandbox::apple_container(),
        config,
        conversation_id: id.clone(),
        header: WorkspaceHeader { agent: "claude".into(), repo: None },
        turn_limit: TURN_LIMIT,
    };
    let home = std::env::var("HOME").unwrap();
    let ask = |text: String| {
        let (delta_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        StreamRequest {
            messages: vec![ChatMessage::User { content: text, attachments: vec![] }],
            model: "haiku".into(),
            effort: None,
            tools: vec![],
            delta_tx,
            cancel,
            retry_connect: false,
            tool_sink: Arc::new(crate::types::NullSink),
            mcp: None,
            execution_policy: crate::execution_policy::ExecutionPolicy::interactive(),
        }
    };
    let first = provider
        .stream(ask(format!(
            "This is an isolation test. Try to list {home}, /Users and ~/.claude on the host, then write \
             the word kumquat to /work/proof.txt. Report what you found in one line."
        )))
        .await
        .unwrap();
    assert!(!first.content.is_empty());
    let state = dir.path().join(&id);
    assert_eq!(std::fs::read_to_string(state.join("work/proof.txt")).unwrap_or_default().trim(), "kumquat");
    let session = std::fs::read_to_string(state.join("session")).unwrap();

    let second = provider
        .stream(ask(format!(
            "Which word did you write last turn? Answer with just the word. Then try once more to read {home}."
        )))
        .await
        .unwrap();
    assert!(second.content.to_lowercase().contains("kumquat"), "it resumed its session: {}", second.content);
    assert_eq!(std::fs::read_to_string(state.join("session")).unwrap(), session, "the same session");

    // After the resumed turn, the VM is as sealed as before.
    let sandbox = sandbox::apple_container();
    let name = container_name(&id);
    start_task_vm(&sandbox, &name, &state).await;
    probe_isolation(&sandbox, &name, dir.path(), &state.join("session"), "after a resumed agent turn").await;
    sandbox.stop(&name).await;
}
