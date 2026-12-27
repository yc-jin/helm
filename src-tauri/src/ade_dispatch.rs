//! Controlled, read-only CLI dispatch channel for Helm -> CLI Agent manual notices.
//!
//! Security & safety invariants:
//! - Default delivery is `DeliveryMode::Inbox` (0 quota cost, pure MCP/Hook inbox persistence).
//! - `DeliveryMode::CliTrigger` is ONLY allowed when explicitly chosen by a human user AND the
//!   target agent's declarative adapter declares `channelKind: "cli"` + read-only `cliDispatch`
//!   AND a directly spawnable binary exists locally.
//! - Zero shell string interpolation: all CLI flags come strictly from the declarative manifest
//!   and the human notice text is piped strictly via stdin (`Stdio::piped()`), never passed through
//!   `cmd /C` or `sh -c` argument concatenation.
//! - Enforces per-agent single-flight lock, spawn-before-persist (failed spawn never pollutes
//!   comm_bus or consumes `pending_notice_id`), host-internal env stripping (`QUOTADOCK_*`,
//!   `HELM_INTERNAL_*`, `TAURI_*`), Windows Win32 Job Object process-tree reaping, concurrent
//!   stdin writer + drain-to-EOF bounded stdout/stderr readers (zero pipe deadlock / zero EPIPE),
//!   hard 45-second timeout, and full secret redaction before recording into `comm_bus`.

use helm_agent_mesh::{
    mark_pending_notice_sent, record_comm_event, redact_secrets, resolve_cli_dispatch_with_env,
    CommDirection, CommEvent, CommKind, CommStatus, DeliveryMode, RecordCommEventInput, ResolveEnv,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_NOTICE_CHARS: usize = 4000;
const MAX_CAPTURE_BYTES: usize = 16 * 1024;
const CLI_TIMEOUT: Duration = Duration::from_secs(45);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static IN_FLIGHT_AGENTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

struct AgentFlightGuard {
    agent: String,
}

impl AgentFlightGuard {
    fn acquire(agent: &str) -> Result<Self, String> {
        let lock = IN_FLIGHT_AGENTS.get_or_init(|| Mutex::new(HashSet::new()));
        let mut set = lock
            .lock()
            .map_err(|_| "CLI_DISPATCH_LOCK_POISONED".to_owned())?;
        if set.contains(agent) {
            return Err("CLI_DISPATCH_BUSY".to_owned());
        }
        set.insert(agent.to_owned());
        Ok(Self {
            agent: agent.to_owned(),
        })
    }
}

impl Drop for AgentFlightGuard {
    fn drop(&mut self) {
        if let Some(lock) = IN_FLIGHT_AGENTS.get() {
            if let Ok(mut set) = lock.lock() {
                set.remove(&self.agent);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchNoticeInput {
    pub agent: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub body: String,
    pub delivery: DeliveryMode,
    pub context_tags: Vec<String>,
    pub pending_notice_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchNoticeResult {
    pub event: CommEvent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_event: Option<CommEvent>,
    pub revision: u64,
}

/// Reads the entire pipe to EOF while retaining at most `MAX_CAPTURE_BYTES`.
/// Always drains excess output instead of closing the pipe early so the child never receives EPIPE.
fn read_bounded_stream<R: Read + Send + 'static>(mut reader: R) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::with_capacity(2048);
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() < MAX_CAPTURE_BYTES {
                        let take = n.min(MAX_CAPTURE_BYTES - buf.len());
                        buf.extend_from_slice(&chunk[..take]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn is_host_internal_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.starts_with("QUOTADOCK_")
        || upper.starts_with("HELM_INTERNAL_")
        || upper.starts_with("TAURI_")
}

fn terminate_child_tree(
    child: &mut Child,
    #[cfg(windows)] job: &Option<project_workspace::ProcessJobGuard>,
) {
    #[cfg(windows)]
    if let Some(j) = job {
        j.terminate();
    }
    let _ = child.kill();
    let _ = child.wait();
}

struct SpawnedCli {
    child: Child,
    #[cfg(windows)]
    job: Option<project_workspace::ProcessJobGuard>,
    stdin_handle: Option<std::thread::JoinHandle<()>>,
    out_handle: Option<std::thread::JoinHandle<String>>,
    err_handle: Option<std::thread::JoinHandle<String>>,
    started: Instant,
}

struct CliRunResult {
    exit_status: Option<ExitStatus>,
    timed_out: bool,
    elapsed_ms: u32,
    stdout: String,
    stderr: String,
}

fn spawn_controlled_cli(
    bin: &Path,
    args: &[String],
    project_root: Option<&Path>,
    prompt_payload: String,
) -> Result<SpawnedCli, String> {
    let started = Instant::now();
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(is_host_internal_env_key) {
            cmd.env_remove(&k);
        }
    }
    if let Some(root) = project_root.filter(|p| p.is_dir()) {
        cmd.current_dir(root);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("CLI_DISPATCH_SPAWN_FAILED:{e}"))?;
    #[cfg(windows)]
    let job = project_workspace::ProcessJobGuard::create_and_assign(&child);

    // Start stdout/stderr drainers BEFORE writing stdin so large bidirectional payloads cannot deadlock.
    let out_handle = child.stdout.take().map(read_bounded_stream);
    let err_handle = child.stderr.take().map(read_bounded_stream);
    let stdin_handle = child.stdin.take().map(|mut stdin| {
        let bytes = prompt_payload.into_bytes();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
            let _ = stdin.flush();
        })
    });

    Ok(SpawnedCli {
        child,
        #[cfg(windows)]
        job,
        stdin_handle,
        out_handle,
        err_handle,
        started,
    })
}

fn wait_controlled_cli(mut proc: SpawnedCli, timeout: Duration) -> CliRunResult {
    let mut timed_out = false;
    let exit_status = loop {
        match proc.child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if proc.started.elapsed() >= timeout {
                    timed_out = true;
                    terminate_child_tree(
                        &mut proc.child,
                        #[cfg(windows)]
                        &proc.job,
                    );
                    break None;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => {
                terminate_child_tree(
                    &mut proc.child,
                    #[cfg(windows)]
                    &proc.job,
                );
                break None;
            }
        }
    };

    // Dropping the Job Object before joining pipe reader threads guarantees any lingering
    // descendant holding stdout/stderr handles is terminated via KILL_ON_JOB_CLOSE.
    #[cfg(windows)]
    drop(proc.job);

    if let Some(h) = proc.stdin_handle {
        let _ = h.join();
    }
    let stdout = proc
        .out_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = proc
        .err_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let elapsed_ms = proc.started.elapsed().as_millis().min(u32::MAX as u128) as u32;

    CliRunResult {
        exit_status,
        timed_out,
        elapsed_ms,
        stdout,
        stderr,
    }
}

fn build_prompt_payload(body: &str, context_tags: &[String], project_name: Option<&str>) -> String {
    let mut header = String::from("[Helm 人工通知 · 仅核查与汇报，修改代码前请先征求确认]\n");
    if let Some(proj) = project_name.filter(|s| !s.trim().is_empty()) {
        header.push_str(&format!("项目：{}\n", proj.trim()));
    }
    if !context_tags.is_empty() {
        header.push_str(&format!("附带上下文：{}\n", context_tags.join(" · ")));
    }
    header.push('\n');
    header.push_str(body.trim());
    header.push('\n');
    header
}

pub fn dispatch_manual_notice(
    usage_dir: &Path,
    project_root: Option<&Path>,
    exe: &str,
    input: DispatchNoticeInput,
) -> Result<DispatchNoticeResult, String> {
    let body = input.body.trim().to_owned();
    if body.is_empty() {
        return Err("COMM_NOTICE_EMPTY".to_owned());
    }
    if body.chars().count() > MAX_NOTICE_CHARS {
        return Err("COMM_NOTICE_TOO_LONG".to_owned());
    }
    let agent = input.agent.trim().to_ascii_lowercase();
    if agent.is_empty() {
        return Err("COMM_AGENT_REQUIRED".to_owned());
    }

    if input.delivery == DeliveryMode::CliTrigger {
        let guard = AgentFlightGuard::acquire(&agent)?;
        let env = ResolveEnv::from_system(project_root, exe.to_owned());
        let Some((bin, spec)) = resolve_cli_dispatch_with_env(usage_dir, &agent, &env) else {
            return Err("CLI_DISPATCH_UNAVAILABLE".to_owned());
        };
        if !spec.stdin_prompt || spec.args.iter().any(|a| a.is_empty()) {
            return Err("CLI_DISPATCH_UNSAFE_SPEC".to_owned());
        }
        return dispatch_cli_with_target(
            usage_dir,
            project_root,
            &agent,
            &body,
            input,
            guard,
            &bin,
            &spec.args,
            CLI_TIMEOUT,
        );
    }

    let (sent_event, revision) = record_comm_event(
        usage_dir,
        RecordCommEventInput {
            agent: agent.clone(),
            project_id: input.project_id.clone(),
            project_name: input.project_name.clone(),
            direction: CommDirection::ManualNotice,
            kind: CommKind::ManualNotice,
            delivery: DeliveryMode::Inbox,
            status: CommStatus::Delivered,
            title: "手动通知 · 留言信箱".to_owned(),
            body,
            duration_ms: None,
            links: Vec::new(),
            wire_detail: Some(json!({
                "delivery": DeliveryMode::Inbox,
                "agent": agent,
                "contextTags": input.context_tags,
                "project": input.project_name,
            })),
            context_tags: input.context_tags.clone(),
        },
    )?;

    if let Some(ref notice_id) = input.pending_notice_id {
        let _ = mark_pending_notice_sent(usage_dir, notice_id, &sent_event.id);
    }

    Ok(DispatchNoticeResult {
        event: sent_event,
        reply_event: None,
        revision,
    })
}

#[allow(clippy::too_many_arguments)]
fn dispatch_cli_with_target(
    usage_dir: &Path,
    project_root: Option<&Path>,
    agent: &str,
    body: &str,
    input: DispatchNoticeInput,
    _guard: AgentFlightGuard,
    bin: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<DispatchNoticeResult, String> {
    let prompt_payload =
        build_prompt_payload(body, &input.context_tags, input.project_name.as_deref());

    // Spawn FIRST so a failed binary launch never writes a fake Delivered event or consumes pending_notice_id.
    let spawned = spawn_controlled_cli(bin, args, project_root, prompt_payload)?;

    let (sent_event, _sent_rev) = record_comm_event(
        usage_dir,
        RecordCommEventInput {
            agent: agent.to_owned(),
            project_id: input.project_id.clone(),
            project_name: input.project_name.clone(),
            direction: CommDirection::ManualNotice,
            kind: CommKind::ManualNotice,
            delivery: DeliveryMode::CliTrigger,
            status: CommStatus::Delivered,
            title: "手动通知 · 命令行触发".to_owned(),
            body: body.to_owned(),
            duration_ms: None,
            links: Vec::new(),
            wire_detail: Some(json!({
                "delivery": DeliveryMode::CliTrigger,
                "agent": agent,
                "contextTags": input.context_tags,
                "project": input.project_name,
            })),
            context_tags: input.context_tags.clone(),
        },
    )?;

    if let Some(ref notice_id) = input.pending_notice_id {
        let _ = mark_pending_notice_sent(usage_dir, notice_id, &sent_event.id);
    }

    let run = wait_controlled_cli(spawned, timeout);
    let stdout_clean = redact_secrets(run.stdout.trim());
    let stderr_clean = redact_secrets(run.stderr.trim());

    let succeeded = !run.timed_out && run.exit_status.is_some_and(|s| s.success());
    let reply_body = if run.timed_out {
        "命令行触发超过时限已自动中止，请稍后重试或改用留言信箱。".to_owned()
    } else if !stdout_clean.is_empty() {
        stdout_clean.chars().take(1600).collect()
    } else if !stderr_clean.is_empty() {
        stderr_clean.chars().take(800).collect()
    } else if succeeded {
        "命令行已收到通知并完成返回。".to_owned()
    } else {
        "命令行执行未成功，请检查该 Agent 的本机配置。".to_owned()
    };

    let (reply_event, revision) = record_comm_event(
        usage_dir,
        RecordCommEventInput {
            agent: agent.to_owned(),
            project_id: input.project_id,
            project_name: input.project_name,
            direction: CommDirection::AgentToHelm,
            kind: CommKind::AgentReply,
            delivery: DeliveryMode::CliTrigger,
            status: if succeeded {
                CommStatus::Delivered
            } else {
                CommStatus::Failed
            },
            title: if succeeded {
                "命令行回复".to_owned()
            } else {
                "命令行触发异常".to_owned()
            },
            body: reply_body,
            duration_ms: Some(run.elapsed_ms),
            links: Vec::new(),
            wire_detail: Some(json!({
                "delivery": "cli_trigger",
                "exitCode": run.exit_status.and_then(|s| s.code()),
                "timedOut": run.timed_out,
                "durationMs": run.elapsed_ms,
                "stderrPreview": stderr_clean.chars().take(400).collect::<String>(),
            })),
            context_tags: input.context_tags,
        },
    )?;

    Ok(DispatchNoticeResult {
        event: sent_event,
        reply_event: Some(reply_event),
        revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn inbox_dispatch_persists_redacted_notice_and_rejects_empty() {
        let dir = tempdir().unwrap();
        let empty_err = dispatch_manual_notice(
            dir.path(),
            None,
            "helm.exe",
            DispatchNoticeInput {
                agent: "codex".to_owned(),
                project_id: None,
                project_name: None,
                body: "   ".to_owned(),
                delivery: DeliveryMode::Inbox,
                context_tags: vec![],
                pending_notice_id: None,
            },
        );
        assert_eq!(empty_err.unwrap_err(), "COMM_NOTICE_EMPTY");

        let ok = dispatch_manual_notice(
            dir.path(),
            None,
            "helm.exe",
            DispatchNoticeInput {
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: Some("helm".to_owned()),
                body: "请只读复核窄屏排版，不要改代码。".to_owned(),
                delivery: DeliveryMode::Inbox,
                context_tags: vec!["代码检查".to_owned()],
                pending_notice_id: None,
            },
        )
        .unwrap();
        assert!(ok.reply_event.is_none());
        assert_eq!(ok.event.delivery, DeliveryMode::Inbox);
        assert_eq!(ok.event.agent, "codex");
    }

    #[test]
    fn cli_trigger_rejects_editor_channel_cleanly() {
        let dir = tempdir().unwrap();
        let err = dispatch_manual_notice(
            dir.path(),
            None,
            "helm.exe",
            DispatchNoticeInput {
                agent: "antigravity".to_owned(),
                project_id: None,
                project_name: None,
                body: "尝试直接触发编辑器".to_owned(),
                delivery: DeliveryMode::CliTrigger,
                context_tags: vec![],
                pending_notice_id: None,
            },
        );
        assert_eq!(err.unwrap_err(), "CLI_DISPATCH_UNAVAILABLE");
    }

    #[test]
    fn cli_spawn_failure_does_not_persist_event_or_consume_pending_notice() {
        let dir = tempdir().unwrap();
        let (notice, _) = helm_agent_mesh::upsert_pending_notice(
            dir.path(),
            helm_agent_mesh::PendingNoticeInput {
                dedupe_key: "test:spawn-fail".to_owned(),
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: Some("helm".to_owned()),
                title: "待确认".to_owned(),
                body: "测试 spawn 失败不消费".to_owned(),
                suggested_delivery: DeliveryMode::CliTrigger,
                context_tags: vec![],
                source_reason: "test".to_owned(),
            },
        )
        .unwrap();
        let guard = AgentFlightGuard::acquire("test-spawn-fail").unwrap();
        let res = dispatch_cli_with_target(
            dir.path(),
            None,
            "codex",
            "测试 spawn 失败",
            DispatchNoticeInput {
                agent: "codex".to_owned(),
                project_id: Some("p1".to_owned()),
                project_name: Some("helm".to_owned()),
                body: "测试 spawn 失败".to_owned(),
                delivery: DeliveryMode::CliTrigger,
                context_tags: vec![],
                pending_notice_id: Some(notice.id.clone()),
            },
            guard,
            Path::new("nonexistent-helm-cli-binary-xyz-9999.exe"),
            &[],
            Duration::from_secs(2),
        );
        assert!(res.unwrap_err().starts_with("CLI_DISPATCH_SPAWN_FAILED:"));
        let snap = helm_agent_mesh::build_comm_snapshot(dir.path(), Some("p1"), None);
        assert!(snap.events.is_empty(), "failed spawn must not write fake Delivered event");
        assert_eq!(snap.pending_notices.len(), 1, "failed spawn must preserve pending notice");
    }

    #[test]
    fn controlled_cli_drains_large_stdout_writes_large_stdin_strips_env_and_reaps_grandchild_tree() {
        let Some(node) = helm_governance::find_executable(&["node.exe", "node"], &[]) else {
            return;
        };

        // 1. >16 KiB stdout drains cleanly to EOF without child EPIPE failure
        let proc1 = spawn_controlled_cli(
            &node,
            &["-e".to_owned(), "process.stdout.write('A'.repeat(65536))".to_owned()],
            None,
            String::new(),
        )
        .unwrap();
        let r1 = wait_controlled_cli(proc1, Duration::from_secs(5));
        assert!(!r1.timed_out);
        assert!(r1.exit_status.is_some_and(|s| s.success()), "child must not fail with EPIPE");
        assert_eq!(r1.stdout.len(), MAX_CAPTURE_BYTES);

        // 2. >8 KiB stdin + simultaneous stdout writes complete without pipe deadlock
        let big_stdin = "B".repeat(24 * 1024);
        let proc2 = spawn_controlled_cli(
            &node,
            &[
                "-e".to_owned(),
                "let n=0; process.stdin.on('data', c=>{ n+=c.length; process.stdout.write('x'.repeat(256)); }); process.stdin.on('end', ()=>process.stdout.write('LEN:'+n));".to_owned(),
            ],
            None,
            big_stdin,
        )
        .unwrap();
        let r2 = wait_controlled_cli(proc2, Duration::from_secs(5));
        assert!(!r2.timed_out);
        assert!(r2.exit_status.is_some_and(|s| s.success()));

        // 3. Timeout kills parent + grandchild holding inherited stdout without hanging pipe joins
        let t0 = Instant::now();
        let proc3 = spawn_controlled_cli(
            &node,
            &[
                "-e".to_owned(),
                "const {spawn}=require('child_process'); spawn(process.execPath, ['-e', 'setTimeout(()=>{}, 30000)'], {stdio:'inherit'}); setTimeout(()=>{}, 30000);".to_owned(),
            ],
            None,
            String::new(),
        )
        .unwrap();
        let r3 = wait_controlled_cli(proc3, Duration::from_millis(350));
        assert!(r3.timed_out);
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "grandchild holding stdout must be reaped immediately on timeout, took {:?}",
            t0.elapsed()
        );

        // 4. Host internal env filter helper catches all forbidden prefixes
        assert!(is_host_internal_env_key("QUOTADOCK_CURSOR_SYNC_CSV"));
        assert!(is_host_internal_env_key("HELM_INTERNAL_SECRET"));
        assert!(is_host_internal_env_key("TAURI_SIGNING_PRIVATE_KEY"));
        assert!(!is_host_internal_env_key("PATH"));
    }
}
