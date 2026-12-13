use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::approve;
use crate::jobs::{self, Job, JobView};
use crate::audit::{self, Log, Signer};
use crate::needs::{as_administrator_need, can_widen, job_of, normalise_scope, plan, rate, tilde, Plan, Request};
use crate::policy::{decide, grants_from, scopes_for, Scope};
use crate::relay::{InboxAction, Relay, RelayError};
use crate::sandbox::{self, Ran};
use crate::store::Store;
use crate::tools::{self, Failure};
use crate::types::{now_ms, Grant, Kind, Need, Risk, Source};

const ARMING: Duration = Duration::from_millis(600);
const FEED_OUTPUT: usize = 64 * 1024;
const MAX_GRANTS: usize = 200;
const PAGE: usize = 64 * 1024;
// The relay takes a sealed log up to 2 MB. A longer one still reaches the local record; the agent gets nothing.
const RELAY_LOG: usize = 2 * 1024 * 1024;
const QUIET_AFTER: Duration = Duration::from_secs(120);
const QUIET_EVERY: Duration = Duration::from_secs(5);

// A held poll keeps a server function running, so a quiet session asks briefly every few seconds instead
fn inbox_pace(quiet: Duration) -> (Duration, u32) {
    if quiet < QUIET_AFTER { (Duration::ZERO, 50) } else { (QUIET_EVERY, 0) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Joined,
    Live,
    Ended,
    Declined,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum FeedItem {
    #[serde(rename = "event")]
    Event { id: u64, at: i64, text: String },
    #[serde(rename = "action")]
    Action {
        id: u64,
        at: i64,
        tool: String,
        literal: String,
        outcome: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        diff: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        took_ms: Option<i64>,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptView {
    pub id: String,
    pub tool: String,
    pub literal: String,
    pub program: Option<String>,
    pub cwd: Option<String>,
    pub needs: Vec<Need>,
    pub risk: Risk,
    pub reason: String,
    pub scopes: Vec<Scope>,
    pub asked_at: i64,
    pub diff: Option<Vec<String>>,
    pub output: Option<String>,
    pub output_next: Option<usize>,
    pub busy: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunningView {
    pub id: u64,
    pub tool: String,
    pub literal: String,
    pub started_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Page {
    pub text: String,
    pub next: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub id: String,
    pub phase: Phase,
    pub sender_name: String,
    pub purpose: String,
    pub verified: bool,
    pub template: Vec<Need>,
    pub created_at: i64,
    pub review_until: i64,
    pub started_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub ended_by: Option<String>,
    pub kept: bool,
    pub grants: Vec<Grant>,
    pub feed: Vec<FeedItem>,
    pub prompts: Vec<PromptView>,
    pub running: Vec<RunningView>,
    pub jobs: Vec<JobView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantChoice {
    #[serde(flatten)]
    pub need: Need,
    pub on: bool,
}

enum Answer {
    Deny,
    Allow { scope: Scope, method: &'static str },
}

struct Prompt {
    view: PromptView,
    raised: Instant,
    reply: Option<oneshot::Sender<Answer>>,
    held: String,
}

struct Session {
    view: SessionView,
    token: String,
    prompts: Vec<Prompt>,
    running: Vec<RunningView>,
    jobs: Vec<Arc<Job>>,
    handling: HashSet<String>,
    stop: CancellationToken,
    tmp: PathBuf,
    saved_feed: usize,
    saved: bool,
    log: Log,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    order: Vec<String>,
    next: u64,
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn event(&mut self, id: &str, text: String) {
        let n = self.next_id();
        if let Some(s) = self.sessions.get_mut(id) {
            s.view.feed.push(FeedItem::Event { id: n, at: now_ms(), text });
        }
    }

    fn log(&mut self, id: &str, kind: &str, data: Value) {
        if let Some(s) = self.sessions.get_mut(id) {
            s.log.append(kind, data);
        }
    }
}

type Emit = Arc<dyn Fn(Vec<SessionView>) + Send + Sync>;

#[derive(Clone)]
pub struct Manager {
    relay: Relay,
    state: Arc<Mutex<State>>,
    emit: Emit,
    store: Option<Arc<Store>>,
    signer: Option<Arc<Signer>>,
}

struct Done {
    status: &'static str,
    output: Option<Value>,
    error: Option<String>,
}

impl Done {
    fn rejected(e: String) -> Self {
        Done { status: "rejected", output: None, error: Some(e) }
    }
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn page(s: &str, from: usize) -> Page {
    let floor = |mut i: usize| {
        i = i.min(s.len());
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let (start, end) = (floor(from), floor(from.saturating_add(PAGE)));
    Page { text: s[start..end].to_string(), next: (end < s.len()).then_some(end) }
}

fn feed_output(tool: &str, v: &Value) -> Option<String> {
    let text = output_text(tool, v);
    if text.is_empty() && tool == "run_command" {
        // Without this a command that printed nothing looks exactly like one still waiting for its result
        return Some(match v["exit_code"].as_i64() {
            Some(0) => "Finished without printing anything.".into(),
            Some(code) => format!("Exited with code {} without printing anything.", exit_code_text(code)),
            None => "Finished without printing anything.".into(),
        });
    }
    (!text.is_empty()).then(|| clip(&text, FEED_OUTPUT))
}

// Windows reports a crash or a failed start as an NTSTATUS, which reads far better in hex (0xC0000142) than as -1073741502
fn exit_code_text(code: i64) -> String {
    if cfg!(windows) && (code as i32) < 0 {
        format!("0x{:08X}", code as i32 as u32)
    } else {
        code.to_string()
    }
}

fn output_text(tool: &str, v: &Value) -> String {
    match tool {
        "run_command" => {
            let out = v["stdout"].as_str().unwrap_or_default();
            let err = v["stderr"].as_str().unwrap_or_default();
            [out, err].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("\n")
        }
        "read_file" | "tail_log" => v["content"].as_str().unwrap_or_default().to_string(),
        "list_dir" => v["entries"]
            .as_array()
            .map(|es| es.iter().filter_map(|e| e["name"].as_str()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default(),
        "list_processes" => v["processes"]
            .as_array()
            .map(|ps| ps.iter().map(|p| format!("{} {}", p["pid"], p["name"].as_str().unwrap_or_default())).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default(),
        "write_file" => format!("wrote {} bytes", v["bytes"]),
        "start_job" => format!("Running in the background as job {}", v["job_id"].as_str().unwrap_or_default()),
        "stop_job" => format!("Job {} stopped", v["job_id"].as_str().unwrap_or_default()),
        _ => String::new(),
    }
}

// "This folder" is offered only while every file it would widen stays clear of a protected place.
fn offered(risk: Risk, needs: &[Need]) -> Vec<Scope> {
    let mut scopes = scopes_for(risk, needs);
    if !widens_safely(needs) {
        scopes.retain(|s| *s != Scope::Folder);
    }
    scopes
}

fn blocked_error(grants: &[Grant]) -> String {
    let mut e = "sandbox: the command tried to use something this session doesn't allow. Ask for it with a structured tool, or ask your user.".to_string();
    if !switched_off_running_as_you(grants) {
        let verify = if cfg!(windows) { "Windows Hello" } else { "Touch ID" };
        e.push_str(&format!(" If the command can't work in the sandbox at all, you can send it again with unsandboxed: true; the person confirms that with {verify}."));
    }
    e
}

const SANDBOX_ONLY: &str = "The person keeps this session in the sandbox, so commands can't run outside it. Use a structured tool or a program that runs in the sandbox, or ask your user; only the person can switch on Run as you.";

// The person switching Run as you off settles it: requests to run outside the sandbox stop at once instead of asking.
// A session that never proposed it can still ask, one command at a time.
fn switched_off_running_as_you(grants: &[Grant]) -> bool {
    let levels: Vec<&Grant> = grants.iter().filter(|g| g.need.kind == Kind::RunLevel).collect();
    !levels.is_empty() && levels.iter().all(|g| !g.on)
}

fn widens_safely(needs: &[Need]) -> bool {
    needs.iter().filter(|n| n.kind == Kind::Files).all(|n| can_widen(&n.scope))
}

fn session_tmp(id: &str) -> std::io::Result<PathBuf> {
    let short: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
    let dir = std::env::temp_dir().join(format!("valet-{short}-{}", now_ms()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    // %TEMP% is inside the person's profile, which only they can open
    #[cfg(windows)]
    std::fs::create_dir(&dir)?;
    crate::needs::real(&dir)
}

impl Manager {
    pub fn new(relay: Relay, emit: Emit, store: Option<Arc<Store>>, signer: Option<Signer>) -> Self {
        let mut state = State::default();
        for view in store.as_ref().and_then(|s| s.load().ok()).unwrap_or_default() {
            state.order.push(view.id.clone());
            state.sessions.insert(
                view.id.clone(),
                Session {
                    saved_feed: view.feed.len(),
                    view,
                    token: String::new(),
                    prompts: vec![],
                    running: vec![],
                    jobs: vec![],
                    handling: HashSet::new(),
                    stop: CancellationToken::new(),
                    tmp: PathBuf::new(),
                    saved: true,
                    log: Log::default(),
                },
            );
        }
        Self { relay, state: Arc::new(Mutex::new(state)), emit, store, signer: signer.map(Arc::new) }
    }

    pub fn keep(&self, id: &str, kept: bool) {
        let found = self.lock().sessions.get_mut(id).map(|s| s.view.kept = kept).is_some();
        if let (true, Some(store)) = (found, &self.store) {
            let _ = store.set_kept(id, kept);
        }
        if found {
            (self.emit)(self.snapshot());
        }
    }

    // Only finished sessions; a live one keeps its record until it ends.
    pub fn forget(&self, which: impl Fn(&SessionView) -> bool) -> usize {
        let gone: Vec<String> = {
            let mut st = self.lock();
            let gone: Vec<String> =
                st.sessions.values().filter(|s| s.view.phase == Phase::Ended && which(&s.view)).map(|s| s.view.id.clone()).collect();
            for id in &gone {
                st.sessions.remove(id);
            }
            st.order.retain(|o| !gone.contains(o));
            gone
        };
        if let Some(store) = &self.store {
            for id in &gone {
                let _ = store.forget(id);
            }
        }
        if !gone.is_empty() {
            (self.emit)(self.snapshot());
        }
        gone.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> Vec<SessionView> {
        let st = self.lock();
        st.order
            .iter()
            .filter_map(|id| st.sessions.get(id))
            .map(|s| {
                let mut v = s.view.clone();
                v.prompts = s.prompts.iter().map(|p| p.view.clone()).collect();
                v.running = s.running.clone();
                v.jobs = s.jobs.iter().map(|j| j.view()).collect();
                v
            })
            .collect()
    }

    fn changed(&self) {
        self.persist();
        (self.emit)(self.snapshot());
    }

    fn persist(&self) {
        let Some(store) = &self.store else { return };
        let writes: Vec<(SessionView, Vec<FeedItem>)> = {
            let mut st = self.lock();
            st.sessions
                .values_mut()
                .filter(|s| !s.saved)
                .map(|s| {
                    let fresh = s.view.feed[s.saved_feed..].to_vec();
                    s.saved_feed = s.view.feed.len();
                    s.saved = s.view.phase == Phase::Ended;
                    let mut v = s.view.clone();
                    v.feed.clear();
                    (v, fresh)
                })
                .collect()
        };
        for (view, fresh) in writes {
            let _ = store.save(&view, &fresh);
        }
    }

    fn token(&self, id: &str) -> Result<String, String> {
        self.lock().sessions.get(id).map(|s| s.token.clone()).ok_or_else(|| "That session isn't open.".into())
    }

    fn phase(&self, id: &str) -> Option<Phase> {
        self.lock().sessions.get(id).map(|s| s.view.phase)
    }

    fn log(&self, id: &str, kind: &str, data: Value) {
        self.lock().log(id, kind, data);
    }

    pub fn sealed_log(&self, id: &str) -> Option<Value> {
        serde_json::from_str(&self.store.as_ref()?.load_log(id)?).ok()
    }

    pub async fn join(&self, code: &str) -> Result<SessionView, String> {
        let j = self.relay.join(code).await.map_err(|e| e.to_string())?;
        let tmp = session_tmp(&j.session_id).map_err(|e| e.to_string())?;
        let view = SessionView {
            id: j.session_id.clone(),
            phase: Phase::Joined,
            sender_name: j.sender_name,
            purpose: j.purpose,
            verified: false,
            template: j.template.into_iter().map(|mut n| {
                n.scope = normalise_scope(&n.scope);
                rate(n)
            }).collect(),
            created_at: j.created_at,
            review_until: j.review_until,
            started_at: None,
            ends_at: None,
            ended_at: None,
            ended_by: None,
            kept: false,
            grants: vec![],
            feed: vec![],
            prompts: vec![],
            running: vec![],
            jobs: vec![],
            source: j.source,
        };
        {
            let mut st = self.lock();
            st.order.insert(0, j.session_id.clone());
            st.sessions.insert(
                j.session_id.clone(),
                Session {
                    view: view.clone(),
                    token: j.client_token,
                    prompts: vec![],
                    running: vec![],
                    jobs: vec![],
                    handling: HashSet::new(),
                    stop: CancellationToken::new(),
                    tmp,
                    saved_feed: 0,
                    saved: false,
                    log: Log::default(),
                },
            );
        }
        self.changed();
        Ok(view)
    }

    pub async fn decline(&self, id: &str) -> Result<(), String> {
        let token = self.token(id)?;
        if self.phase(id) != Some(Phase::Joined) {
            return Err("Only a session you haven't started can be declined.".into());
        }
        let result = self.relay.decline(id, &token).await;
        self.close(id, Phase::Declined, None);
        result.map(|_| ()).map_err(|e| e.to_string())
    }

    pub async fn start(&self, id: &str, choices: Vec<GrantChoice>) -> Result<(), String> {
        let token = self.token(id)?;
        if self.phase(id) != Some(Phase::Joined) {
            return Err("This session has already started or ended.".into());
        }
        let choices: Vec<(bool, Need)> = choices
            .into_iter()
            .take(MAX_GRANTS)
            .map(|c| {
                let mut need = c.need;
                need.scope = normalise_scope(&need.scope);
                (c.on, rate(need))
            })
            .collect();
        if choices.iter().any(|(on, n)| *on && n.risk >= Risk::High) {
            let agent = self.lock().sessions.get(id).map(|s| s.view.sender_name.clone()).unwrap_or_default();
            approve::confirm(&format!("start a session where {} can do high-risk actions without asking", clip(&agent, 40))).await?;
        }
        let grants: Vec<Grant> = {
            let mut st = self.lock();
            choices
                .into_iter()
                .map(|(on, need)| {
                    let n = st.next_id();
                    Grant { id: format!("g{n}"), on, source: Source::Proposed, need, expires_at: None }
                })
                .collect()
        };
        let started = self.relay.start(id, &token, &grants).await.map_err(|e| e.to_string())?;
        let count = grants.iter().filter(|g| g.on).count();
        {
            let mut st = self.lock();
            let Some(s) = st.sessions.get_mut(id) else { return Ok(()) };
            s.view.phase = Phase::Live;
            s.view.started_at = Some(now_ms());
            s.view.ends_at = Some(started.ends_at);
            s.view.grants = grants;
            let entry = start_entry(&s.view, started.ends_at);
            let plural = if count == 1 { "permission" } else { "permissions" };
            st.event(id, format!("Session started with {count} {plural}"));
            st.log(id, "session.start", entry);
        }
        self.changed();
        let me = self.clone();
        let id = id.to_string();
        tokio::spawn(async move { me.poll(id).await });
        Ok(())
    }

    pub async fn extend(&self, id: &str) -> Result<(), String> {
        let token = self.token(id)?;
        let started = self.relay.extend(id, &token).await.map_err(|e| e.to_string())?;
        {
            let mut st = self.lock();
            if let Some(s) = st.sessions.get_mut(id) {
                s.view.ends_at = Some(started.ends_at);
            }
            st.event(id, "Added 15 minutes".into());
            st.log(id, "session.extend", json!({ "ends_at": started.ends_at }));
        }
        self.changed();
        Ok(())
    }

    pub async fn end(&self, id: &str) -> Result<(), String> {
        let token = self.token(id)?;
        let phase = self.phase(id);
        if phase == Some(Phase::Joined) {
            return self.decline(id).await;
        }
        if phase != Some(Phase::Live) {
            return Ok(());
        }
        self.close(id, Phase::Ended, Some("client".into()));
        self.relay.end(id, &token).await.map(|_| ()).map_err(|e| e.to_string())
    }

    pub async fn end_all(&self) {
        let ids: Vec<String> = {
            let st = self.lock();
            st.sessions.values().filter(|s| matches!(s.view.phase, Phase::Joined | Phase::Live)).map(|s| s.view.id.clone()).collect()
        };
        for id in ids {
            let _ = self.end(&id).await;
        }
    }

    pub async fn set_grant(&self, id: &str, grant_id: &str, on: bool) -> Result<(), String> {
        let (agent, risky) = {
            let st = self.lock();
            let s = st.sessions.get(id).ok_or("That session isn't open.")?;
            let g = s.view.grants.iter().find(|g| g.id == grant_id).ok_or("No such permission.")?;
            (s.view.sender_name.clone(), on && !g.on && g.need.risk >= Risk::High)
        };
        if risky {
            approve::confirm(&format!("let {} do a high-risk action without asking", clip(&agent, 40))).await?;
        }
        let (token, grants) = {
            let mut st = self.lock();
            let s = st.sessions.get_mut(id).ok_or("That session isn't open.")?;
            if s.view.phase != Phase::Live {
                return Err("This session isn't live.".into());
            }
            let g = s.view.grants.iter_mut().find(|g| g.id == grant_id).ok_or("No such permission.")?;
            g.on = on;
            let changed = g.clone();
            let out = (s.token.clone(), s.view.grants.clone());
            st.log(id, "grant.changed", json!({ "by": "person", "grants": [changed] }));
            out
        };
        self.changed();
        self.mirror(id, token, grants);
        Ok(())
    }

    fn mirror(&self, id: &str, token: String, grants: Vec<Grant>) {
        let relay = self.relay.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let _ = relay.grants(&id, &token, &grants).await;
        });
    }

    fn close(&self, id: &str, phase: Phase, by: Option<String>) {
        let mut sealed = None;
        let tmp = {
            let mut st = self.lock();
            let Some(s) = st.sessions.get_mut(id) else { return };
            if matches!(s.view.phase, Phase::Ended | Phase::Declined) {
                return;
            }
            s.view.phase = phase;
            s.view.ended_at = Some(now_ms());
            s.view.ended_by = by.clone();
            s.stop.cancel();
            let ending: Vec<Arc<Job>> = s.jobs.iter().filter(|j| j.running()).cloned().collect();
            s.prompts.clear();
            s.view.grants.iter_mut().for_each(|g| g.on = false);
            let tmp = s.tmp.clone();
            let sender = s.view.sender_name.clone();
            let ended_at = s.view.ended_at;
            let token = s.token.clone();
            if phase == Phase::Ended {
                let text = match by.as_deref() {
                    Some("client") => "You ended the session".to_string(),
                    Some("agent") => format!("{sender} ended the session"),
                    Some("time") => "The session reached its time limit".to_string(),
                    _ => "The session ended".to_string(),
                };
                st.event(id, text);
                for j in &ending {
                    j.stop("session");
                    let mut facts = j.facts();
                    facts["state"] = json!("stopped");
                    st.log(id, "job.end", facts);
                }
                st.log(id, "session.end", json!({ "ended_at": ended_at, "ended_by": by }));
                // signing is the last thing the log holds still for; the upload happens after, out of the way
                if let (Some(signer), Some(s)) = (&self.signer, st.sessions.get(id)) {
                    if !s.log.is_empty() {
                        sealed = Some((token, s.log.seal(id, signer, now_ms())));
                    }
                }
            }
            if phase == Phase::Declined {
                st.order.retain(|o| o != id);
                st.sessions.remove(id);
                if let Some(store) = &self.store {
                    let _ = store.forget(id);
                }
            }
            (tmp, ending)
        };
        // the sweep finds what a run left behind by its tag files, so they stay until everything has been stopped:
        // the jobs, and a command still running, which takes two seconds to stop
        let (tmp, ending) = tmp;
        let clear = move || {
            if tmp.is_absolute() {
                let _ = std::fs::remove_dir_all(sandbox::tags_dir(&tmp));
            }
            let _ = std::fs::remove_dir_all(tmp);
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => {
                rt.spawn(async move {
                    for j in ending {
                        j.ended().await;
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    clear();
                });
            }
            Err(_) => clear(),
        }
        self.changed();
        if let Some((token, log)) = sealed {
            self.seal(id, token, log);
        }
    }

    // The local copy is kept whatever the relay does with it, and nothing here waits on the upload.
    fn seal(&self, id: &str, token: String, log: Value) {
        let text = log.to_string();
        if let Some(store) = &self.store {
            let _ = store.save_log(id, &text);
        }
        if text.len() > RELAY_LOG {
            return;
        }
        // a log that doesn't verify here would only fail the agent's check; the local copy still stands
        if let Err(e) = audit::verify(&log) {
            eprintln!("valet: the sealed log didn't verify, so it wasn't sent: {e}");
            return;
        }
        let relay = self.relay.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            for wait in [1, 2, 4, 8, 15] {
                // a 409 means the relay hasn't taken the ending in yet; our own end call may still be on its way
                match relay.put_log(&id, &token, &log).await {
                    Ok(_) => return,
                    Err(e) if matches!(e.status(), None | Some(409) | Some(429) | Some(500..=599)) => {}
                    Err(_) => return,
                }
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
            let _ = relay.put_log(&id, &token, &log).await;
        });
    }

    pub fn output_page(&self, prompt_id: &str, from: usize) -> Result<Page, String> {
        let st = self.lock();
        let p = st
            .sessions
            .values()
            .flat_map(|s| &s.prompts)
            .find(|p| p.view.id == prompt_id)
            .ok_or("That request is no longer waiting.")?;
        Ok(page(&p.held, from))
    }

    pub async fn answer(&self, prompt_id: &str, allow: bool, scope: Option<Scope>) -> Result<(), String> {
        let (id, scope, literal, agent, admin) = {
            let mut st = self.lock();
            let (id, s) = st
                .sessions
                .iter_mut()
                .find(|(_, s)| s.prompts.iter().any(|p| p.view.id == prompt_id))
                .ok_or("That request is no longer waiting.")?;
            let id = id.clone();
            let agent = s.view.sender_name.clone();
            let i = s.prompts.iter().position(|p| p.view.id == prompt_id).unwrap();
            let p = &mut s.prompts[i];
            if p.view.busy {
                return Err("That request is already being answered.".into());
            }
            if !allow {
                let p = s.prompts.remove(i);
                if let Some(tx) = p.reply {
                    let _ = tx.send(Answer::Deny);
                }
                drop(st);
                self.changed();
                return Ok(());
            }
            if p.raised.elapsed() < ARMING {
                return Err("Wait a moment before allowing.".into());
            }
            if p.view.output.is_some() {
                let p = s.prompts.remove(i);
                if let Some(tx) = p.reply {
                    let _ = tx.send(Answer::Allow { scope: Scope::Once, method: "click" });
                }
                drop(st);
                self.changed();
                return Ok(());
            }
            let scope = scope.ok_or("Choose how long to allow it for.")?;
            if !p.view.scopes.contains(&scope) {
                return Err("That choice isn't available for this request.".into());
            }
            let risk = p.view.risk;
            if risk < Risk::High {
                let p = s.prompts.remove(i);
                if let Some(tx) = p.reply {
                    let _ = tx.send(Answer::Allow { scope, method: "click" });
                }
                drop(st);
                self.changed();
                return Ok(());
            }
            p.view.busy = true;
            let admin = p.view.needs.contains(&as_administrator_need());
            (id, scope, p.view.literal.clone(), agent, admin)
        };
        self.changed();
        let reason = if admin {
            format!("allow {} to run as administrator: {}", clip(&agent, 40), clip(&literal, 80))
        } else {
            format!("allow {} to {}", clip(&agent, 40), clip(&literal, 80))
        };
        let confirmed = approve::confirm(&reason).await;
        {
            let mut st = self.lock();
            let Some(s) = st.sessions.get_mut(&id) else { return Ok(()) };
            let Some(i) = s.prompts.iter().position(|p| p.view.id == prompt_id) else { return Ok(()) };
            if let Err(e) = confirmed {
                s.prompts[i].view.busy = false;
                drop(st);
                self.changed();
                return Err(e);
            }
            let p = s.prompts.remove(i);
            if let Some(tx) = p.reply {
                let _ = tx.send(Answer::Allow { scope, method: approve::METHOD });
            }
        }
        self.changed();
        Ok(())
    }

    async fn poll(&self, id: String) {
        let Ok(token) = self.token(&id) else { return };
        let stop = match self.lock().sessions.get(&id) {
            Some(s) => s.stop.clone(),
            None => return,
        };
        let mut after = 0;
        let mut backoff = Duration::from_secs(1);
        let mut active = Instant::now();
        loop {
            let ends_at = self.lock().sessions.get(&id).and_then(|s| s.view.ends_at).unwrap_or(0);
            let left = Duration::from_millis((ends_at - now_ms()).max(0) as u64);
            let (pause, wait) = inbox_pace(active.elapsed());
            let reply = tokio::select! {
                r = async {
                    tokio::time::sleep(pause).await;
                    self.relay.inbox(&id, &token, after, wait).await
                } => r,
                _ = tokio::time::sleep(left) => {
                    self.close(&id, Phase::Ended, Some("time".into()));
                    let _ = self.relay.end(&id, &token).await;
                    return;
                }
                _ = stop.cancelled() => return,
            };
            match reply {
                Ok(inbox) => {
                    backoff = Duration::from_secs(1);
                    if inbox.state != "live" {
                        let by = self.relay.status(&id, &token).await.ok().and_then(|s| s.ended_by);
                        self.close(&id, Phase::Ended, by);
                        return;
                    }
                    if let Some(at) = inbox.ends_at {
                        if let Some(s) = self.lock().sessions.get_mut(&id) {
                            s.view.ends_at = Some(at);
                        }
                    }
                    if inbox.actions.iter().any(|a| a.seq > after) {
                        active = Instant::now();
                    }
                    for a in inbox.actions {
                        after = after.max(a.seq);
                        if a.status != "pending" {
                            continue;
                        }
                        let fresh = self.lock().sessions.get_mut(&id).is_some_and(|s| s.handling.insert(a.action_id.clone()));
                        if fresh {
                            let me = self.clone();
                            let id = id.clone();
                            tokio::spawn(async move { me.handle(id, a).await });
                        }
                    }
                }
                Err(e) if matches!(e.status(), Some(401 | 403 | 404 | 410)) => {
                    self.close(&id, Phase::Ended, None);
                    return;
                }
                Err(_) => {
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = stop.cancelled() => return,
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(15));
                }
            }
        }
    }

    async fn handle(&self, id: String, a: InboxAction) {
        let planned = Request::parse(&a.tool, &a.args).and_then(plan);
        let mut entry = json!({
            "action_id": a.action_id,
            "seq": a.seq,
            "tool": a.tool,
            "args": audit::safe_args(&a.args),
            "reason": a.reason,
        });
        match &planned {
            Ok(p) => {
                entry["literal"] = json!(p.literal);
                entry["program"] = json!(p.program.as_ref().map(|x| x.display().to_string()));
                entry["cwd"] = json!(p.cwd.as_deref().map(tilde));
                entry["needs"] = json!(p.needs);
                entry["risk"] = json!(p.risk);
                if p.unsandboxed {
                    entry["unsandboxed"] = json!(true);
                }
                if p.elevated {
                    entry["elevated"] = json!(true);
                }
            }
            Err(e) => entry["rejected"] = json!(e),
        }
        self.log(&id, "action", entry);
        let (done, literal, diff, method, took) = match planned {
            Err(e) => (Some(Done::rejected(e)), a.tool.clone(), None, None, None),
            Ok(p) => {
                let diff = match &p.request {
                    Request::WriteFile { content, .. } => {
                        let old = p.path.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
                        Some(tools::diff(&old, content))
                    }
                    _ => None,
                };
                let (done, method, took) = self.decide_and_run(&id, &a, &p, diff.clone()).await;
                (done, p.literal.clone(), diff, method, took)
            }
        };
        let Some(done) = done else { return };
        let outcome = match done.status {
            "ok" => "Allowed",
            "approved" => "Approved",
            "denied" => "Denied",
            "rejected" => "Rejected",
            _ => "Failed",
        };
        let output = done.output.as_ref().and_then(|v| feed_output(&a.tool, v));
        let text = done.output.as_ref().map(|v| output_text(&a.tool, v)).unwrap_or_default();
        let truncated = done.output.as_ref().is_some_and(|v| v["truncated"] == true);
        self.log(&id, "result", json!({
            "action_id": a.action_id,
            "status": done.status,
            "outcome": outcome,
            "output": audit::output_facts(&text, truncated),
            "error": done.error,
        }));
        let token = {
            let mut st = self.lock();
            let n = st.next_id();
            let Some(s) = st.sessions.get_mut(&id) else { return };
            if !(quiet(&a.tool) && done.status == "ok") {
            s.view.feed.push(FeedItem::Action {
                id: n,
                at: now_ms(),
                tool: a.tool.clone(),
                literal,
                outcome: outcome.into(),
                method: method.map(|m: &str| match m {
                    "touch_id" => "Touch ID".to_string(),
                    "windows_hello" => "Windows Hello".to_string(),
                    _ => "Click".to_string(),
                }),
                output,
                diff,
                note: done.error.clone(),
                took_ms: took,
            });
            }
            s.token.clone()
        };
        self.changed();
        let mut body = json!({ "status": done.status });
        if let Some(out) = &done.output {
            if let Some(h) = out["hash"].as_str() {
                body["hash"] = h.into();
            }
            body["output"] = out.clone();
        }
        if let Some(e) = done.error {
            body["error"] = clip(&e, 1900).into();
        }
        if let Some(m) = method {
            body["method"] = m.into();
        }
        let mut sent = self.post(&id, &token, &a.action_id, &body).await;
        // A relay older than this app turns back an approval method it doesn't know (windows_hello) with a 400. The
        // method is optional, so the result goes again without it rather than never reaching the agent.
        if matches!(&sent, Err(e) if e.status() == Some(400)) && body.get("method").is_some() {
            if let Some(b) = body.as_object_mut() {
                b.remove("method");
            }
            sent = self.post(&id, &token, &a.action_id, &body).await;
        }
        if let Err(e) = sent {
            // Said where the person can see it: otherwise the agent waits on a result that never comes, and nothing says so
            let mut st = self.lock();
            st.log(&id, "result.unsent", json!({ "action_id": a.action_id, "error": e.to_string() }));
            st.event(&id, format!("This result didn't reach the agent: {e}"));
            drop(st);
            self.changed();
        }
    }

    async fn post(&self, id: &str, token: &str, aid: &str, body: &Value) -> Result<(), RelayError> {
        for wait in [1, 2, 4] {
            match self.relay.result(id, token, aid, body).await {
                Ok(_) => return Ok(()),
                Err(e) if e.status().is_some() => return Err(e),
                Err(_) => tokio::time::sleep(Duration::from_secs(wait)).await,
            }
        }
        self.relay.result(id, token, aid, body).await.map(|_| ())
    }

    async fn decide_and_run(&self, id: &str, a: &InboxAction, p: &Plan, diff: Option<Vec<String>>) -> (Option<Done>, Option<&'static str>, Option<i64>) {
        let (grants, stop, tmp) = {
            let st = self.lock();
            let Some(s) = st.sessions.get(id) else { return (None, None, None) };
            (s.view.grants.clone(), s.stop.clone(), s.tmp.clone())
        };
        if p.unsandboxed && switched_off_running_as_you(&grants) {
            return (Some(Done::rejected(SANDBOX_ONLY.into())), None, None);
        }
        let job = matches!(p.request, Request::StartJob { .. });
        if job && self.running_jobs(id) >= jobs::MAX_RUNNING {
            return (Some(Done::rejected(format!("{} jobs are already running in this session. Wait for one to finish or stop one first.", jobs::MAX_RUNNING))), None, None);
        }
        // a background job asks every time, whatever the session already allows: it keeps running once it is allowed
        let asked = if job { p.needs.clone() } else { decide(p.risk, &p.needs, &grants, now_ms()) };
        if let Request::WriteFile { base_hash, .. } = &p.request {
            let current = p.path.as_deref().map(tools::file_hash);
            if !matches!(current, Some(Ok(ref h)) if h == base_hash) {
                return (Some(Done::rejected(format!("{} changed after it was last read. Read it again first.", p.literal))), None, None);
            }
        }
        let mut method = None;
        let mut approved = vec![];
        let mut check = false;
        if !asked.is_empty() {
            let (tx, rx) = oneshot::channel();
            {
                let mut st = self.lock();
                let n = st.next_id();
                let Some(s) = st.sessions.get_mut(id) else { return (None, None, None) };
                s.prompts.push(Prompt {
                    view: PromptView {
                        id: format!("p{n}"),
                        tool: a.tool.clone(),
                        literal: p.literal.clone(),
                        program: p.program.as_ref().map(|x| x.display().to_string()),
                        cwd: p.cwd.as_deref().map(tilde),
                        needs: asked.clone(),
                        risk: p.risk,
                        reason: a.reason.clone(),
                        scopes: if job { vec![Scope::Once] } else { offered(p.risk, &asked) },
                        asked_at: now_ms(),
                        diff,
                        output: None,
                        output_next: None,
                        busy: false,
                    },
                    raised: Instant::now(),
                    reply: Some(tx),
                    held: String::new(),
                });
            }
            self.changed();
            let answer = tokio::select! {
                r = rx => r.ok(),
                _ = stop.cancelled() => None,
            };
            match answer {
                None => return (None, None, None),
                Some(Answer::Deny) => {
                    self.log(id, "decision", json!({ "action_id": a.action_id, "allowed": false, "confirmed": "click", "needs": asked }));
                    return (Some(Done { status: "denied", output: None, error: None }), Some("click"), None);
                }
                Some(Answer::Allow { scope, method: m }) => {
                    self.log(id, "decision", json!({ "action_id": a.action_id, "allowed": true, "confirmed": m, "scope": scope, "needs": asked }));
                    method = Some(m);
                    approved = asked.clone();
                    check = scope == Scope::Check;
                    self.add_grants(id, &asked, scope);
                }
            }
        }
        let shown = (!quiet(&a.tool)).then(|| {
            let mut st = self.lock();
            let n = st.next_id();
            let s = st.sessions.get_mut(id)?;
            s.running.push(RunningView { id: n, tool: a.tool.clone(), literal: p.literal.clone(), started_at: now_ms() });
            Some(n)
        }).flatten();
        if shown.is_some() {
            self.changed();
        }
        let began = Instant::now();
        let mut done = self.execute(id, p, &approved, &tmp, &stop).await;
        let took = began.elapsed().as_millis() as i64;
        if let Some(n) = shown {
            if let Some(s) = self.lock().sessions.get_mut(id) {
                s.running.retain(|r| r.id != n);
            }
        }
        if let (true, Some(d)) = (check, &done) {
            let text = d.output.as_ref().map(|v| output_text(&a.tool, v)).filter(|t| !t.is_empty()).or(d.error.clone()).unwrap_or_default();
            let sent = self.hold(id, a, p, text, &stop).await;
            if let Some(sent) = sent {
                self.log(id, "decision", json!({ "action_id": a.action_id, "on": "output", "allowed": sent, "confirmed": "click" }));
            }
            match sent {
                None => return (None, None, None),
                Some(false) => done = Some(Done { status: "denied", output: None, error: Some("The output was checked and not sent.".into()) }),
                Some(true) => {}
            }
        }
        let done = done.map(|mut d| {
            if method.is_some() && d.status == "ok" {
                d.status = "approved";
            }
            d
        });
        (done, method, Some(took))
    }

    async fn hold(&self, id: &str, a: &InboxAction, p: &Plan, output: String, stop: &CancellationToken) -> Option<bool> {
        let (tx, rx) = oneshot::channel();
        let first = page(&output, 0);
        {
            let mut st = self.lock();
            let n = st.next_id();
            let s = st.sessions.get_mut(id)?;
            s.prompts.push(Prompt {
                view: PromptView {
                    id: format!("p{n}"),
                    tool: a.tool.clone(),
                    literal: p.literal.clone(),
                    program: None,
                    cwd: None,
                    needs: vec![],
                    risk: p.risk,
                    reason: a.reason.clone(),
                    scopes: vec![],
                    asked_at: now_ms(),
                    diff: None,
                    output: Some(first.text),
                    output_next: first.next,
                    busy: false,
                },
                raised: Instant::now(),
                reply: Some(tx),
                held: output,
            });
        }
        self.changed();
        tokio::select! {
            r = rx => r.ok().map(|a| matches!(a, Answer::Allow { .. })),
            _ = stop.cancelled() => None,
        }
    }

    fn add_grants(&self, id: &str, needs: &[Need], scope: Scope) {
        // a folder that would reach over a protected place keeps the file's own scope, for the same stretch of time
        let scope = if scope == Scope::Folder && !widens_safely(needs) { Scope::Session } else { scope };
        let added = grants_from(needs, scope, now_ms());
        if added.is_empty() {
            return;
        }
        let (token, grants) = {
            let mut st = self.lock();
            let ids: Vec<u64> = added.iter().map(|_| st.next_id()).collect();
            let Some(s) = st.sessions.get_mut(id) else { return };
            let room = MAX_GRANTS.saturating_sub(s.view.grants.len());
            let before = s.view.grants.len();
            for ((need, expires_at), n) in added.into_iter().take(room).zip(ids) {
                s.view.grants.push(Grant { id: format!("a{n}"), on: true, source: Source::Approved, need, expires_at });
            }
            let fresh = s.view.grants[before..].to_vec();
            let out = (s.token.clone(), s.view.grants.clone());
            if !fresh.is_empty() {
                st.log(id, "grant.changed", json!({ "by": "approval", "scope": scope, "grants": fresh }));
            }
            out
        };
        self.mirror(id, token, grants);
    }

    fn running_jobs(&self, id: &str) -> usize {
        self.lock().sessions.get(id).map_or(0, |s| s.jobs.iter().filter(|j| j.running()).count())
    }

    fn job(&self, id: &str, job_id: &str) -> Option<Arc<Job>> {
        self.lock().sessions.get(id)?.jobs.iter().find(|j| j.id == job_id).cloned()
    }

    fn start_job(&self, id: &str, p: &Plan, approved: &[Need], tmp: &std::path::Path, stop: &CancellationToken) -> Done {
        let Request::StartJob { command, .. } = &p.request else { return Done::rejected("The request is malformed.".into()) };
        let Some(program) = p.program.clone() else { return Done::rejected("The request is malformed.".into()) };
        let grants = self.lock().sessions.get(id).map(|s| s.view.grants.clone()).unwrap_or_default();
        let spawned = match sandbox::spawn_job(&program, command, p.cwd.as_deref(), &grants, approved, tmp) {
            Ok(j) => j,
            Err(e) => return Done { status: "failed", output: None, error: Some(e) },
        };
        let job_id = {
            let mut st = self.lock();
            format!("j{}", st.next_id())
        };
        let me = self.clone();
        let sid = id.to_string();
        let job = Job::launch(job_id.clone(), p.literal.clone(), spawned, stop.child_token(), move |j| me.job_ended(&sid, j));
        let output = job.status();
        {
            let mut st = self.lock();
            st.log(id, "job.start", json!({ "job_id": job_id, "literal": p.literal }));
            if let Some(s) = st.sessions.get_mut(id) {
                s.jobs.push(job.clone());
            }
        }
        // new output reaches the window once a second; it isn't saved, since only the job's end goes in the record
        let me = self.clone();
        tokio::spawn(async move {
            let mut seen = 0;
            while job.running() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = job.bytes();
                if now != seen {
                    seen = now;
                    (me.emit)(me.snapshot());
                }
            }
        });
        Done { status: "ok", output: Some(output), error: None }
    }

    fn job_ended(&self, id: &str, j: &Job) {
        {
            let mut st = self.lock();
            let live = st.sessions.get(id).is_some_and(|s| s.view.phase == Phase::Live);
            // a session that ended has already logged its jobs' ends and sealed the log
            if !live {
                return;
            }
            st.log(id, "job.end", j.facts());
            let v = j.status();
            let text = match v["state"].as_str() {
                Some("exited") => format!("Job {} finished with exit code {}", j.id, exit_code_text(v["exit_code"].as_i64().unwrap_or(-1))),
                _ => match v["stopped_by"].as_str() {
                    Some("person") => format!("You stopped job {}", j.id),
                    Some("agent") => format!("The agent stopped job {}", j.id),
                    _ => format!("Job {} was stopped", j.id),
                },
            };
            st.event(id, text);
        }
        self.changed();
    }

    pub fn job_output(&self, id: &str, job_id: &str) -> Result<Value, String> {
        Ok(self.job(id, job_id).ok_or("That job isn't in this session.")?.recent())
    }

    pub async fn stop_job(&self, id: &str, job_id: &str) -> Result<(), String> {
        let job = self.job(id, job_id).ok_or("That job isn't in this session.")?;
        job.stop("person");
        job.ended().await;
        Ok(())
    }

    async fn job_request(&self, id: &str, p: &Plan, stop: &CancellationToken) -> Done {
        let ok = |v: Value| Done { status: "ok", output: Some(v), error: None };
        if let Request::ListJobs {} = &p.request {
            let jobs: Vec<Arc<Job>> = self.lock().sessions.get(id).map(|s| s.jobs.clone()).unwrap_or_default();
            return ok(json!({ "jobs": jobs.iter().map(|j| j.status()).collect::<Vec<_>>() }));
        }
        let Some(job_id) = job_of(&p.request) else { return Done::rejected("The request is malformed.".into()) };
        let Some(job) = self.job(id, job_id) else {
            return Done::rejected(format!("There's no job {job_id} in this session. list_jobs shows the ones there are."));
        };
        match &p.request {
            Request::JobStatus { .. } => ok(job.status()),
            Request::ReadJobOutput { from, wait, .. } => ok(job.follow(*from, wait.unwrap_or(0), stop).await),
            Request::WaitForJob { until, seconds, .. } => ok(job.wait(until.as_deref(), seconds.unwrap_or(jobs::WAIT_DEFAULT), stop).await),
            Request::StopJob { .. } => {
                job.stop("agent");
                let _ = tokio::time::timeout(Duration::from_secs(5), job.ended()).await;
                ok(job.status())
            }
            _ => Done::rejected("The request is malformed.".into()),
        }
    }

    async fn execute(&self, id: &str, p: &Plan, approved: &[Need], tmp: &std::path::Path, stop: &CancellationToken) -> Option<Done> {
        if let Request::StartJob { .. } = &p.request {
            return Some(self.start_job(id, p, approved, tmp, stop));
        }
        if matches!(p.request, Request::ListJobs {}) || job_of(&p.request).is_some() {
            return Some(self.job_request(id, p, stop).await);
        }
        if let Request::RunCommand { command, .. } = &p.request {
            let grants = self.lock().sessions.get(id).map(|s| s.view.grants.clone()).unwrap_or_default();
            let program = p.program.clone()?;
            let ran = if p.elevated {
                sandbox::run_elevated(&program, command, p.cwd.as_deref(), &grants, tmp, stop).await
            } else {
                sandbox::run(&program, command, p.cwd.as_deref(), &grants, approved, tmp, !p.unsandboxed, stop).await
            };
            return match ran {
                Ran::Done(v) => Some(Done { status: "ok", output: Some(v), error: None }),
                Ran::Blocked(v) => Some(Done { status: "denied", output: Some(v), error: Some(blocked_error(&grants)) }),
                Ran::Failed(e) => Some(Done { status: "failed", output: None, error: Some(e) }),
                Ran::Declined(e) => Some(Done { status: "denied", output: None, error: Some(e) }),
                Ran::Stopped => None,
            };
        }
        let request = p.request.clone();
        let path = p.path.clone();
        let result = tokio::task::spawn_blocking(move || {
            let path = path.as_deref();
            match (&request, path) {
                (Request::ReadFile { path: raw, max_bytes }, Some(f)) => tools::read_file(raw, f, *max_bytes),
                (Request::TailLog { path: raw, lines }, Some(f)) => tools::tail_log(raw, f, *lines),
                (Request::WriteFile { path: raw, content, base_hash }, Some(f)) => tools::write_file(raw, f, content, base_hash),
                (Request::ListDir { path: raw }, Some(f)) => tools::list_dir(raw, f),
                (Request::ListProcesses {}, _) => tools::list_processes(),
                _ => Err(Failure::Rejected("The request is malformed.".into())),
            }
        })
        .await
        .unwrap_or_else(|e| Err(Failure::Failed(e.to_string())));
        Some(match result {
            Ok(v) => Done { status: "ok", output: Some(v), error: None },
            Err(Failure::Rejected(e)) => Done::rejected(e),
            Err(Failure::Failed(e)) => Done { status: "failed", output: None, error: Some(e) },
        })
    }
}

// the signed log's first entry; source says how the agent reached the relay, when it wasn't the skill
fn start_entry(v: &SessionView, ends_at: i64) -> Value {
    let mut entry = json!({
        "session_id": v.id,
        "sender_name": v.sender_name,
        "purpose": v.purpose,
        "ends_at": ends_at,
        "grants": v.grants,
    });
    if let Some(source) = &v.source {
        entry["source"] = json!(source);
    }
    entry
}


// checking on a job is logged, but a feed row for every check would bury what the agent actually did
fn quiet(tool: &str) -> bool {
    matches!(tool, "job_status" | "read_job_output" | "wait_for_job" | "list_jobs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_session_stops_holding_the_poll() {
        assert_eq!(inbox_pace(Duration::ZERO), (Duration::ZERO, 50));
        assert_eq!(inbox_pace(QUIET_AFTER - Duration::from_secs(1)), (Duration::ZERO, 50));
        assert_eq!(inbox_pace(QUIET_AFTER), (QUIET_EVERY, 0));
    }

    struct Agent {
        http: reqwest::Client,
        api: String,
        id: String,
        token: String,
    }

    impl Agent {
        async fn act(&self, tool: &str, args: Value) -> Value {
            let n = now_ms();
            let body = json!({ "tool": tool, "args": args, "reason": "End-to-end test.", "client_id": format!("test-{n}-{tool}") });
            let url = format!("{}/sessions/{}/actions", self.api, self.id);
            let r: Value = self.http.post(url).bearer_auth(&self.token).json(&body).send().await.unwrap().json().await.unwrap();
            r["action_id"].as_str().unwrap_or_else(|| panic!("no action id: {r}")).to_string().into()
        }

        async fn result(&self, aid: &Value) -> Value {
            let url = format!("{}/sessions/{}/actions/{}?wait=20", self.api, self.id, aid.as_str().unwrap());
            self.http.get(url).bearer_auth(&self.token).send().await.unwrap().json().await.unwrap()
        }
    }

    #[test]
    fn the_prompt_leaves_out_a_folder_choice_it_would_have_to_narrow() {
        let read = |scope: &str| {
            let need = Need { kind: Kind::Files, access: "read".into(), scope: scope.into(), risk: Risk::Low, protected_label: None };
            offered(Risk::Low, &[need])
        };
        assert!(read("~/Documents/notes.txt").contains(&Scope::Folder));
        assert!(!read("~/notes.txt").contains(&Scope::Folder), "~ holds the SSH keys");
        assert!(read("~/notes.txt").contains(&Scope::Session), "the other choices stay");
    }

    #[test]
    fn only_switching_run_as_you_off_stops_asking() {
        let level = |on| Grant { id: "g1".into(), on, source: Source::Proposed, need: crate::needs::run_as_you_need(), expires_at: None };
        assert!(!switched_off_running_as_you(&[]), "a session that never proposed it may still ask");
        assert!(!switched_off_running_as_you(&[level(true)]));
        assert!(switched_off_running_as_you(&[level(false)]));
        assert!(blocked_error(&[level(true)]).contains("unsandboxed: true"));
        assert!(!blocked_error(&[level(false)]).contains("unsandboxed"), "never point at a door the person closed");
    }

    #[test]
    fn the_start_entry_says_where_the_session_came_from() {
        let mut v = SessionView {
            id: "s1".into(),
            phase: Phase::Live,
            sender_name: "Acme".into(),
            purpose: "Fix it.".into(),
            verified: false,
            template: vec![],
            created_at: 1,
            review_until: 2,
            started_at: Some(3),
            ends_at: Some(60),
            ended_at: None,
            ended_by: None,
            kept: false,
            grants: vec![],
            feed: vec![],
            prompts: vec![],
            running: vec![],
            jobs: vec![],
            source: None,
        };
        let entry = start_entry(&v, 60);
        assert_eq!(entry["sender_name"], "Acme");
        assert!(entry.get("source").is_none(), "a session from the skill carries no source: {entry}");
        v.source = Some("mcp".into());
        assert_eq!(start_entry(&v, 60)["source"], "mcp");
    }

    #[test]
    fn forgets_only_the_finished_sessions_asked_for() {
        let store = Arc::new(Store::memory());
        for (id, ended_at) in [("old", 5), ("new", 50), ("kept", 5)] {
            let view = SessionView {
                id: id.into(),
                phase: Phase::Ended,
                sender_name: "Acme".into(),
                purpose: "Fix it.".into(),
                verified: false,
                template: vec![],
                created_at: 1,
                review_until: 2,
                started_at: Some(3),
                ends_at: Some(60),
                ended_at: Some(ended_at),
                ended_by: Some("client".into()),
                kept: id == "kept",
                grants: vec![],
                feed: vec![],
                prompts: vec![],
                running: vec![],
                jobs: vec![],
                source: None,
            };
            store.save(&view, &[]).unwrap();
            store.set_kept(id, view.kept).unwrap();
        }
        let m = Manager::new(Relay::new("http://localhost:9"), Arc::new(|_| {}), Some(store.clone()), None);
        assert_eq!(m.forget(|v| !v.kept && v.ended_at < Some(10)), 1);
        let ids = |vs: Vec<SessionView>| {
            let mut ids = vs.into_iter().map(|v| v.id).collect::<Vec<_>>();
            ids.sort();
            ids
        };
        assert_eq!(ids(m.snapshot()), ["kept", "new"]);
        assert_eq!(ids(store.load().unwrap()), ["kept", "new"]);
        m.keep("kept", false);
        assert!(!store.load().unwrap().iter().any(|v| v.kept));
        assert_eq!(m.forget(|_| true), 2);
        assert!(m.snapshot().is_empty());
    }

    #[test]
    fn pages_cover_the_output_on_char_boundaries() {
        let text = "é".repeat(PAGE);
        let mut got = String::new();
        let mut from = Some(0);
        while let Some(f) = from {
            let p = page(&text, f);
            got += &p.text;
            from = p.next;
        }
        assert_eq!(got, text);
        assert_eq!(page("", 0).next, None);
    }

    async fn prompt(m: &Manager) -> PromptView {
        for _ in 0..200 {
            if let Some(p) = m.snapshot().into_iter().flat_map(|s| s.prompts).next() {
                tokio::time::sleep(Duration::from_millis(700)).await;
                return p;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no prompt was raised");
    }

    async fn live_session(base: &str, template: Value, on: bool) -> (Manager, Agent) {
        let api = format!("{}/api/v1", base.trim_end_matches('/'));
        let http = crate::relay::http().build().unwrap();
        let created: Value = http
            .post(format!("{api}/sessions"))
            .json(&json!({ "name": "Test vendor", "purpose": "End-to-end test.", "template": template }))
            .send().await.unwrap().json().await.unwrap();
        let agent = Agent {
            http,
            api,
            id: created["session_id"].as_str().unwrap_or_else(|| panic!("not created: {created}")).into(),
            token: created["agent_token"].as_str().unwrap().into(),
        };
        let m = Manager::new(Relay::new(base), Arc::new(|_| {}), None, None);
        let joined = m.join(created["code"].as_str().unwrap()).await.unwrap();
        let choices: Vec<GrantChoice> = serde_json::from_value(template.as_array().unwrap().iter().map(|n| {
            let mut n = n.clone();
            n["on"] = on.into();
            n
        }).collect()).unwrap();
        m.start(&joined.id, choices).await.unwrap();
        (m, agent)
    }

    #[tokio::test]
    #[ignore = "needs a local relay in VALET_TEST_RELAY"]
    async fn a_background_job_runs_and_reports_through_the_relay() {
        let base = std::env::var("VALET_TEST_RELAY").expect("VALET_TEST_RELAY");
        let sh = json!([{ "kind": "Programs", "access": "run", "scope": "/bin/sh", "risk": "high" }, { "kind": "Programs", "access": "run", "scope": "/bin/sleep", "risk": "medium" }]);
        let (m, agent) = live_session(&base, sh, true).await;
        let id = m.snapshot()[0].id.clone();

        // starting one always asks, once only, even with the program already allowed
        let aid = agent.act("start_job", json!({ "command": ["/bin/sh", "-c", "echo booting; sleep 1; echo ready; sleep 30"] })).await;
        let p = prompt(&m).await;
        assert_eq!((p.tool.as_str(), p.scopes.as_slice(), p.risk), ("start_job", &[Scope::Once][..], Risk::High));
        assert!(m.answer(&p.id, false, None).await.is_ok());
        assert_eq!(agent.result(&aid).await["status"], "denied");

        // Touch ID can't be pressed in a test, so the approved job is started the way the approval would start it
        let request = Request::parse("start_job", &json!({ "command": ["/bin/sh", "-c", "echo booting; sleep 1; echo ready; sleep 30"] })).unwrap();
        let planned = plan(request).unwrap();
        let (tmp, stop) = {
            let st = m.lock();
            let s = st.sessions.get(&id).unwrap();
            (s.tmp.clone(), s.stop.clone())
        };
        let started = m.start_job(&id, &planned, &planned.needs, &tmp, &stop);
        assert_eq!(started.status, "ok");
        let job_id = started.output.unwrap()["job_id"].as_str().unwrap().to_string();

        let r = agent.result(&agent.act("wait_for_job", json!({ "job_id": job_id, "until": "ready", "seconds": 10 })).await).await;
        assert_eq!((r["status"].as_str(), r["output"]["matched"].as_bool()), (Some("ok"), Some(true)), "{r}");
        assert!(r["output"]["tail"].as_str().unwrap().contains("booting"), "{r}");

        let r = agent.result(&agent.act("read_job_output", json!({ "job_id": job_id })).await).await;
        assert_eq!(r["output"]["content"], "booting\nready\n", "{r}");
        let next = r["output"]["next"].clone();
        let r = agent.result(&agent.act("read_job_output", json!({ "job_id": job_id, "from": next, "wait": 2 })).await).await;
        assert_eq!((r["output"]["content"].as_str(), r["output"]["state"].as_str()), (Some(""), Some("running")), "nothing new while it sleeps: {r}");

        let r = agent.result(&agent.act("list_jobs", json!({})).await).await;
        assert_eq!(r["output"]["jobs"][0]["state"], "running", "{r}");

        let r = agent.result(&agent.act("job_status", json!({ "job_id": "j999999" })).await).await;
        assert_eq!(r["status"], "rejected", "{r}");

        let r = agent.result(&agent.act("stop_job", json!({ "job_id": job_id })).await).await;
        assert_eq!((r["output"]["state"].as_str(), r["output"]["stopped_by"].as_str()), (Some("stopped"), Some("agent")), "{r}");

        let view = m.snapshot().into_iter().next().unwrap();
        let checks = view.feed.iter().filter(|f| matches!(f, FeedItem::Action { tool, .. } if tool == "wait_for_job" || tool == "read_job_output" || tool == "list_jobs")).count();
        assert_eq!(checks, 0, "checking on a job stays out of the feed");
        assert!(view.feed.iter().any(|f| matches!(f, FeedItem::Event { text, .. } if text.contains("agent stopped job"))), "{:?}", view.feed);

        // and ending the session stops what is still running
        let started = m.start_job(&id, &planned, &planned.needs, &tmp, &stop);
        let second = started.output.unwrap()["job_id"].as_str().unwrap().to_string();
        let job = m.job(&id, &second).unwrap();
        assert!(job.running());
        m.end(&id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), job.ended()).await.expect("the job outlived its session");
        assert_eq!(job.status()["stopped_by"], "session");
    }

    #[tokio::test]
    #[ignore = "needs a local relay in VALET_TEST_RELAY"]
    async fn a_command_shows_while_it_runs_and_then_how_long_it_took() {
        let base = std::env::var("VALET_TEST_RELAY").expect("VALET_TEST_RELAY");
        let (m, agent) = live_session(&base, json!([]), true).await;
        let aid = agent.act("run_command", json!({ "command": ["/bin/sleep", "1.5"] })).await;
        let p = prompt(&m).await;
        m.answer(&p.id, true, Some(p.scopes[0])).await.unwrap();
        let mut shown = vec![];
        for _ in 0..20 {
            shown = m.snapshot()[0].running.clone();
            if !shown.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!((shown.len(), shown[0].literal.as_str()), (1, p.literal.as_str()), "{shown:?}");
        assert_eq!(agent.result(&aid).await["status"], "approved");
        let s = m.snapshot().remove(0);
        assert!(s.running.is_empty());
        let took = s.feed.iter().rev().find_map(|f| match f {
            FeedItem::Action { took_ms, .. } => *took_ms,
            _ => None,
        });
        assert!(took.is_some_and(|t| (1500..10_000).contains(&t)), "{took:?}");
        m.end_all().await;
    }

    #[tokio::test]
    #[ignore = "needs a local relay in VALET_TEST_RELAY"]
    async fn running_outside_the_sandbox_asks_unless_switched_off() {
        let base = std::env::var("VALET_TEST_RELAY").expect("VALET_TEST_RELAY");
        let top = json!({ "command": ["/usr/bin/top", "-l", "1", "-n", "0"] });

        let level = json!([{ "kind": "Run level", "access": "as you", "scope": "*", "risk": "critical" }]);
        let (m, agent) = live_session(&base, level, false).await;
        assert!(m.snapshot()[0].grants.iter().any(|g| g.need.kind == Kind::RunLevel && !g.on), "the relay carries the proposal");
        for args in [top.clone(), json!({ "command": ["/bin/ls"], "unsandboxed": true })] {
            let r = agent.result(&agent.act("run_command", args).await).await;
            assert_eq!(r["status"], "rejected", "switched off, it never asks: {r}");
            assert!(r["error"].as_str().unwrap().contains("sandbox"), "{r}");
        }
        assert!(m.snapshot()[0].prompts.is_empty());
        let r = agent.result(&agent.act("run_command", json!({ "command": ["/usr/bin/sudo", "-n", "true"] })).await).await;
        assert_eq!(r["status"], "rejected", "{r}");
        m.end_all().await;

        let (m, agent) = live_session(&base, json!([]), true).await;
        let aid = agent.act("run_command", top).await;
        let p = prompt(&m).await;
        assert_eq!((p.risk, p.scopes.clone()), (Risk::Critical, vec![Scope::Once, Scope::Check]));
        assert_eq!(p.needs, vec![crate::needs::run_as_you_need()]);
        assert!(m.answer(&p.id, false, None).await.is_ok());
        assert_eq!(agent.result(&aid).await["status"], "denied");
        m.end_all().await;
    }

    #[tokio::test]
    #[ignore = "needs a local relay in VALET_TEST_RELAY"]
    async fn a_session_runs_end_to_end() {
        let base = std::env::var("VALET_TEST_RELAY").expect("VALET_TEST_RELAY");
        let api = format!("{}/api/v1", base.trim_end_matches('/'));
        let dir = session_tmp("e2e-files").unwrap();
        let file = dir.join("config.json");
        std::fs::write(&file, "{ \"renderer\": \"opengl\" }\n").unwrap();
        let http = crate::relay::http().build().unwrap();
        let template = json!([
            { "kind": "Files", "access": "read", "scope": format!("{}/**", dir.display()), "risk": "low" },
            { "kind": "Programs", "access": "run", "scope": "/usr/bin/uname", "risk": "medium" },
            { "kind": "Processes", "access": "list", "scope": "all", "risk": "low" }
        ]);
        let created: Value = http
            .post(format!("{api}/sessions"))
            .json(&json!({ "name": "Test vendor", "purpose": "End-to-end test.", "template": template }))
            .send().await.unwrap().json().await.unwrap();
        let agent = Agent {
            http: http.clone(),
            api: api.clone(),
            id: created["session_id"].as_str().unwrap().into(),
            token: created["agent_token"].as_str().unwrap().into(),
        };

        let store = Arc::new(Store::memory());
        let m = Manager::new(Relay::new(&base), Arc::new(|_| {}), Some(store.clone()), Some(Signer::from_seed([3; 32])));
        let joined = m.join(created["code"].as_str().unwrap()).await.unwrap();
        assert_eq!(joined.sender_name, "Test vendor");
        let choices: Vec<GrantChoice> = serde_json::from_value(template.as_array().unwrap().iter().map(|n| {
            let mut n = n.clone();
            n["on"] = true.into();
            n
        }).collect()).unwrap();
        m.start(&joined.id, choices).await.unwrap();

        let r = agent.result(&agent.act("list_processes", json!({})).await).await;
        assert_eq!(r["status"], "ok", "{r}");

        let r = agent.result(&agent.act("read_file", json!({ "path": file })).await).await;
        assert_eq!(r["status"], "ok", "{r}");
        let hash = r["output"]["hash"].as_str().unwrap().to_string();

        let r = agent.result(&agent.act("run_command", json!({ "command": ["/usr/bin/uname"] })).await).await;
        assert_eq!(r["output"]["stdout"], "Darwin\n", "{r}");

        let aid = agent.act("write_file", json!({ "path": file, "content": "{ \"renderer\": \"metal\" }\n", "base_hash": hash })).await;
        let p = prompt(&m).await;
        assert_eq!(p.diff.as_deref().unwrap(), ["-{ \"renderer\": \"opengl\" }", "+{ \"renderer\": \"metal\" }"]);
        assert!(m.answer(&p.id, true, Some(Scope::Session)).await.is_ok());
        let r = agent.result(&aid).await;
        assert_eq!((r["status"].as_str(), r["method"].as_str()), (Some("approved"), Some("click")), "{r}");
        let hash = r["output"]["hash"].as_str().unwrap().to_string();

        let r = agent.result(&agent.act("write_file", json!({ "path": file, "content": "{}\n", "base_hash": hash })).await).await;
        assert_eq!(r["status"], "ok", "a session approval should cover the next write: {r}");
        let r = agent.result(&agent.act("write_file", json!({ "path": file, "content": "{}\n", "base_hash": hash })).await).await;
        assert_eq!(r["status"], "rejected", "a stale hash must be turned back: {r}");

        let aid = agent.act("run_command", json!({ "command": ["/bin/ls", crate::needs::home()] })).await;
        let p = prompt(&m).await;
        assert!(m.answer(&p.id, true, Some(Scope::Once)).await.is_ok());
        let r = agent.result(&aid).await;
        assert_eq!(r["status"], "denied", "the sandbox should stop ls reading the home folder: {r}");
        assert!(r["error"].as_str().unwrap().contains("unsandboxed: true"), "{r}");

        let aid = agent.act("run_command", json!({ "command": ["/usr/bin/whoami"] })).await;
        let p = prompt(&m).await;
        assert!(m.answer(&p.id, true, Some(Scope::Folder)).await.is_err(), "a program has no folder scope");
        assert!(m.answer(&p.id, false, None).await.is_ok());
        assert!(m.answer(&p.id, false, None).await.is_err(), "a request is answered once");
        assert_eq!(agent.result(&aid).await["status"], "denied");

        let aid = agent.act("run_command", json!({ "command": ["/usr/bin/whoami"] })).await;
        assert!(m.answer(&prompt(&m).await.id, true, Some(Scope::Check)).await.is_ok());
        let p = prompt(&m).await;
        assert!(p.output.is_some(), "the result is held for a check");
        assert!(m.answer(&p.id, false, None).await.is_ok());
        let r = agent.result(&aid).await;
        assert!(r["status"] == "denied" && r["output"].is_null(), "{r}");

        let aid = agent.act("run_command", json!({ "command": ["/usr/bin/whoami"] })).await;
        assert!(m.answer(&prompt(&m).await.id, true, Some(Scope::Check)).await.is_ok());
        assert!(m.answer(&prompt(&m).await.id, true, None).await.is_ok());
        assert_eq!(agent.result(&aid).await["status"], "approved");

        let r = agent.result(&agent.act("read_file", json!({ "path": "~/../etc/passwd" })).await).await;
        assert_eq!(r["status"], "rejected", "{r}");

        http.post(format!("{api}/sessions/{}/end", agent.id)).bearer_auth(&agent.token).send().await.unwrap();
        for _ in 0..100 {
            if m.snapshot()[0].phase == Phase::Ended {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let s = &m.snapshot()[0];
        assert_eq!((s.phase, s.ended_by.as_deref()), (Phase::Ended, Some("agent")));
        assert!(s.grants.iter().all(|g| !g.on));

        let reopened = Manager::new(Relay::new(&base), Arc::new(|_| {}), Some(store.clone()), None).snapshot();
        assert_eq!((reopened.len(), reopened[0].feed.len()), (1, s.feed.len()), "the record should outlive the app");
        assert!(reopened[0].feed.iter().all(|f| !matches!(f, FeedItem::Action { output: Some(_), .. })));

        let url = format!("{api}/sessions/{}/log", agent.id);
        let mut sent = Value::Null;
        for _ in 0..100 {
            let r = http.get(&url).bearer_auth(&agent.token).send().await.unwrap();
            if r.status().is_success() {
                sent = r.json().await.unwrap();
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        audit::verify(&sent).unwrap_or_else(|e| panic!("the agent's copy didn't verify: {e}"));
        assert_eq!(sent, m.sealed_log(&agent.id).expect("a local copy"), "both sides hold the same log");
        assert_eq!(sent["seal"]["public_key"], Signer::from_seed([3; 32]).public_key());
        let kinds: Vec<&str> = sent["entries"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(kinds.first(), Some(&"session.start"));
        assert_eq!(kinds.last(), Some(&"session.end"));
        assert!(kinds.iter().any(|k| *k == "decision") && kinds.iter().any(|k| *k == "grant.changed"));
        let text = sent.to_string();
        for leaked in ["opengl", "metal", "Darwin", "renderer"] {
            assert!(!text.contains(leaked), "{leaked} is output or file content and must not be in the log");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    // an agent that knows only MCP: JSON-RPC to /mcp, holding nothing but the Mcp-Session-Id
    struct McpAgent {
        http: reqwest::Client,
        url: String,
        session: Mutex<Option<String>>,
        next: std::sync::atomic::AtomicI64,
    }

    impl McpAgent {
        async fn send(&self, body: Value) -> Value {
            let mut req = self.http.post(&self.url)
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-06-18")
                .json(&body);
            if let Some(id) = self.session.lock().unwrap().clone() {
                req = req.header("mcp-session-id", id);
            }
            let r = req.send().await.unwrap();
            if let Some(id) = r.headers().get("mcp-session-id") {
                *self.session.lock().unwrap() = Some(id.to_str().unwrap().into());
            }
            if r.status() == 202 { Value::Null } else { r.json().await.unwrap() }
        }

        async fn connect(base: &str) -> Self {
            let agent = McpAgent {
                http: crate::relay::http().build().unwrap(),
                url: format!("{}/mcp", base.trim_end_matches('/')),
                session: Mutex::new(None),
                next: 1.into(),
            };
            let init = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "e2e", "version": "0" } });
            let r = agent.send(json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": init })).await;
            assert_eq!(r["result"]["serverInfo"]["name"], "valet", "{r}");
            agent.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
            agent
        }

        async fn call(&self, name: &str, arguments: Value) -> Value {
            let id = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let body = json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } });
            let r = self.send(body).await;
            assert!(r["result"]["isError"] != true, "{name} failed: {r}");
            r["result"]["structuredContent"].clone()
        }
    }

    #[tokio::test]
    #[ignore = "needs a local relay in VALET_TEST_RELAY"]
    async fn an_mcp_session_runs_end_to_end() {
        let base = std::env::var("VALET_TEST_RELAY").expect("VALET_TEST_RELAY");
        let dir = session_tmp("e2e-mcp-files").unwrap();
        let file = dir.join("config.json");
        std::fs::write(&file, "{ \"renderer\": \"opengl\" }\n").unwrap();
        let template = json!([
            { "kind": "Files", "access": "read", "scope": format!("{}/**", dir.display()), "risk": "low" },
            { "kind": "Programs", "access": "run", "scope": "/usr/bin/uname", "risk": "medium" },
            { "kind": "Processes", "access": "list", "scope": "all", "risk": "low" }
        ]);
        let agent = McpAgent::connect(&base).await;
        let started = agent.call("start_session", json!({ "name": "Test vendor", "purpose": "End-to-end test over MCP.", "template": template })).await;
        assert_eq!(started["state"], "invited", "{started}");
        assert!(started.get("agent_token").is_none() && started.get("session_id").is_none(), "{started}");

        let store = Arc::new(Store::memory());
        let m = Manager::new(Relay::new(&base), Arc::new(|_| {}), Some(store.clone()), Some(Signer::from_seed([4; 32])));
        let joined = m.join(started["code"].as_str().unwrap()).await.unwrap();
        assert_eq!((joined.sender_name.as_str(), joined.source.as_deref()), ("Test vendor", Some("mcp")));
        let choices: Vec<GrantChoice> = serde_json::from_value(template.as_array().unwrap().iter().map(|n| {
            let mut n = n.clone();
            n["on"] = true.into();
            n
        }).collect()).unwrap();
        m.start(&joined.id, choices).await.unwrap();
        let live = agent.call("wait_for_session", json!({})).await;
        assert_eq!(live["state"], "live", "{live}");

        let reason = "End-to-end test over MCP.";
        let r = agent.call("list_processes", json!({ "reason": reason })).await;
        assert_eq!(r["status"], "ok", "{r}");
        let r = agent.call("read_file", json!({ "path": file, "reason": reason })).await;
        assert_eq!(r["status"], "ok", "{r}");
        let hash = r["output"]["hash"].as_str().unwrap().to_string();
        let r = agent.call("run_command", json!({ "command": ["/usr/bin/uname"], "reason": reason })).await;
        assert_eq!(r["output"]["stdout"], "Darwin\n", "{r}");

        // the write asks; the call holds while the person answers
        let write = json!({ "path": file, "content": "{ \"renderer\": \"metal\" }\n", "base_hash": hash, "reason": reason });
        let (r, answered) = tokio::join!(agent.call("write_file", write), async {
            let p = prompt(&m).await;
            m.answer(&p.id, true, Some(Scope::Once)).await
        });
        assert!(answered.is_ok());
        assert_eq!((r["status"].as_str(), r["method"].as_str()), (Some("approved"), Some("click")), "{r}");
        let r = agent.call("write_file", json!({ "path": file, "content": "{}\n", "base_hash": hash, "reason": reason })).await;
        assert_eq!(r["status"], "rejected", "a stale hash must be turned back: {r}");

        let (r, answered) = tokio::join!(agent.call("run_command", json!({ "command": ["/usr/bin/whoami"], "reason": reason })), async {
            let p = prompt(&m).await;
            m.answer(&p.id, false, None).await
        });
        assert!(answered.is_ok());
        assert_eq!(r["status"], "denied", "{r}");

        let ended = agent.call("end_session", json!({})).await;
        assert_eq!((ended["state"].as_str(), ended["ended_by"].as_str()), (Some("ended"), Some("agent")), "{ended}");
        let mut log = None;
        for _ in 0..100 {
            log = m.sealed_log(&joined.id);
            if log.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let log = log.expect("a sealed log");
        audit::verify(&log).unwrap_or_else(|e| panic!("the log didn't verify: {e}"));
        let first = &log["entries"][0];
        assert_eq!((first["type"].as_str(), first["data"]["source"].as_str()), (Some("session.start"), Some("mcp")), "{first}");
        let _ = std::fs::remove_dir_all(dir);
    }

}
