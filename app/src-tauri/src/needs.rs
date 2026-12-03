use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::policy::max_risk;
use crate::types::{Kind, Need, Risk};

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "tool", content = "args", rename_all = "snake_case")]
pub enum Request {
    // network: the agent says the command reaches the network, so the person is asked for it even when the program
    // (a shell, say) doesn't show it
    RunCommand {
        command: Vec<String>,
        cwd: Option<String>,
        #[serde(default)]
        network: bool,
        #[serde(default)]
        unsandboxed: bool,
        // Windows only: run as administrator through UAC, outside the sandbox. Never inferred from the program; the
        // agent asks for it by name and the person confirms it every time.
        #[serde(default)]
        elevated: bool,
    },
    ReadFile { path: String, max_bytes: Option<u64> },
    WriteFile { path: String, content: String, base_hash: String },
    ListDir { path: String },
    TailLog { path: String, lines: Option<usize> },
    ListProcesses {},
    StartJob {
        command: Vec<String>,
        cwd: Option<String>,
        #[serde(default)]
        network: bool,
    },
    JobStatus { job_id: String },
    ReadJobOutput { job_id: String, from: Option<u64>, wait: Option<u64> },
    WaitForJob { job_id: String, until: Option<String>, seconds: Option<u64> },
    StopJob { job_id: String },
    ListJobs {},
}

impl Request {
    pub fn parse(tool: &str, args: &Value) -> Result<Self, String> {
        let empty = args.is_null() || args.as_array().is_some_and(|a| a.is_empty());
        let args = if empty { Value::Object(Default::default()) } else { args.clone() };
        serde_json::from_value(serde_json::json!({ "tool": tool, "args": args }))
            .map_err(|e| format!("The request for {tool} is malformed: {e}"))
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub request: Request,
    pub literal: String,
    pub program: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub path: Option<PathBuf>,
    pub needs: Vec<Need>,
    pub risk: Risk,
    pub unsandboxed: bool,
    pub elevated: bool,
}

#[cfg(unix)]
pub fn search_path() -> Vec<PathBuf> {
    ["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin", "/opt/homebrew/bin"].iter().map(PathBuf::from).collect()
}

#[cfg(windows)]
pub fn search_path() -> Vec<PathBuf> {
    let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()));
    let files = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()));
    let sys = root.join("System32");
    vec![
        sys.clone(),
        root.clone(),
        sys.join("Wbem"),
        sys.join("WindowsPowerShell\\v1.0"),
        sys.join("OpenSSH"),
        files.join("PowerShell\\7"),
        files.join("Git\\cmd"),
        files.join("nodejs"),
    ]
}

#[cfg(unix)]
const PROTECTED: &[(&str, &str)] = &[
    (".ssh", "SSH keys"),
    (".gnupg", "GPG keys"),
    (".aws", "AWS credentials"),
    (".azure", "Azure credentials"),
    (".config/gcloud", "Google Cloud credentials"),
    (".kube", "Kubernetes credentials"),
    (".docker/config.json", "Docker credentials"),
    (".netrc", "Saved logins"),
    (".npmrc", "npm token"),
    (".pypirc", "PyPI token"),
    (".config/gh", "GitHub CLI login"),
    (".git-credentials", "Git credentials"),
    ("Library/Keychains", "Keychains"),
    ("Library/Cookies", "Browser data"),
    ("Library/Safari", "Browser data"),
    ("Library/Application Support/Google/Chrome", "Browser data"),
    ("Library/Application Support/BraveSoftware", "Browser data"),
    ("Library/Application Support/Firefox", "Browser data"),
    ("Library/Application Support/Microsoft Edge", "Browser data"),
    ("Library/Application Support/Arc", "Browser data"),
    ("Library/Application Support/1Password", "Password manager"),
    ("Library/Group Containers/2BUA8C4S2C.com.1password", "Password manager"),
    ("Library/Application Support/Bitwarden", "Password manager"),
    ("Library/Messages", "Messages"),
    ("Library/Mail", "Mail"),
];
#[cfg(unix)]
fn protected_system() -> Vec<(PathBuf, &'static str)> {
    vec![(PathBuf::from("/Library/Keychains"), "Keychains"), (PathBuf::from("/private/etc/sudoers"), "Admin settings")]
}

#[cfg(windows)]
const PROTECTED: &[(&str, &str)] = &[
    (".ssh", "SSH keys"),
    (".gnupg", "GPG keys"),
    ("AppData/Roaming/gnupg", "GPG keys"),
    (".aws", "AWS credentials"),
    (".azure", "Azure credentials"),
    ("AppData/Roaming/gcloud", "Google Cloud credentials"),
    (".kube", "Kubernetes credentials"),
    (".docker/config.json", "Docker credentials"),
    ("_netrc", "Saved logins"),
    (".netrc", "Saved logins"),
    (".npmrc", "npm token"),
    (".pypirc", "PyPI token"),
    ("AppData/Roaming/GitHub CLI", "GitHub CLI login"),
    (".git-credentials", "Git credentials"),
    ("AppData/Roaming/Microsoft/Credentials", "Windows credentials"),
    ("AppData/Local/Microsoft/Credentials", "Windows credentials"),
    ("AppData/Local/Microsoft/Vault", "Windows credentials"),
    ("AppData/Roaming/Microsoft/Protect", "Windows encryption keys"),
    ("AppData/Roaming/Microsoft/Crypto", "Windows encryption keys"),
    ("AppData/Roaming/Microsoft/SystemCertificates", "Windows certificates"),
    ("AppData/Local/Packages", "App data"),
    ("AppData/Local/Google/Chrome", "Browser data"),
    ("AppData/Local/BraveSoftware", "Browser data"),
    ("AppData/Roaming/Mozilla/Firefox", "Browser data"),
    ("AppData/Local/Microsoft/Edge", "Browser data"),
    ("AppData/Local/Microsoft/Windows/INetCookies", "Browser data"),
    ("AppData/Roaming/Microsoft/Windows/Cookies", "Browser data"),
    ("AppData/Local/1Password", "Password manager"),
    ("AppData/Roaming/Bitwarden", "Password manager"),
    ("AppData/Roaming/KeePass", "Password manager"),
    ("AppData/Local/Microsoft/Outlook", "Mail"),
    ("AppData/Roaming/Thunderbird", "Mail"),
];

#[cfg(windows)]
fn protected_system() -> Vec<(PathBuf, &'static str)> {
    let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()));
    vec![(root.join("System32\\config"), "Windows accounts")]
}

#[cfg(unix)]
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "csh", "tcsh", "fish", "env", "xargs", "python", "python3", "perl", "ruby", "node",
    "osascript", "swift", "open",
];
#[cfg(unix)]
const ADMIN: &[&str] = &["sudo", "su", "doas", "login", "dscl", "security", "launchctl", "csrutil", "spctl"];
#[cfg(unix)]
const NETWORK: &[&str] = &[
    "curl", "wget", "nc", "ssh", "scp", "sftp", "rsync", "ping", "telnet", "ftp", "dig", "nslookup", "host", "traceroute",
];

// Windows names are compared lower-case and without .exe
#[cfg(windows)]
const INTERPRETERS: &[&str] = &[
    "cmd", "powershell", "pwsh", "wscript", "cscript", "mshta", "rundll32", "regsvr32", "msiexec", "python", "py", "pythonw",
    "perl", "ruby", "node", "bash", "sh", "wsl", "explorer", "forfiles", "conhost", "msbuild", "installutil",
];
#[cfg(windows)]
const ADMIN: &[&str] = &[
    "sudo", "runas", "reg", "regedit", "regini", "sc", "schtasks", "netsh", "bcdedit", "icacls", "cacls", "takeown", "net",
    "net1", "wmic", "diskpart", "secedit", "auditpol", "vssadmin", "wevtutil", "dism", "sfc", "shutdown", "bitlocker",
    "manage-bde", "cipher", "fsutil", "mountvol", "pnputil", "gpupdate",
];
#[cfg(windows)]
const NETWORK: &[&str] = &[
    "curl", "ping", "tracert", "pathping", "nslookup", "ssh", "scp", "sftp", "ftp", "tftp", "telnet", "bitsadmin", "certutil",
    "finger", "rsync", "wget",
];

const NETWORK_SUBCOMMANDS: &[(&str, &[&str])] = &[
    ("winget", &["install", "upgrade", "update", "download", "source", "search", "show"]),
    ("choco", &["install", "upgrade", "download", "search"]),
    ("scoop", &["install", "update", "bucket", "search"]),
    ("git", &["clone", "fetch", "pull", "push", "ls-remote", "submodule", "remote"]),
    ("brew", &["install", "upgrade", "update", "fetch", "reinstall", "tap"]),
    ("npm", &["install", "i", "ci", "update", "add", "publish"]),
    ("pnpm", &["install", "i", "add", "update", "publish"]),
    ("yarn", &["install", "add", "upgrade", "publish"]),
    ("pip", &["install", "download"]),
    ("pip3", &["install", "download"]),
    ("cargo", &["install", "fetch", "update", "publish"]),
    ("gem", &["install", "update"]),
];

#[cfg(unix)]
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/empty"))
}

// The real profile folder, so it compares equal to canonical paths
#[cfg(windows)]
pub fn home() -> PathBuf {
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let raw = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Users\\Default"));
        real(&raw).unwrap_or(raw)
    })
    .clone()
}

// canonicalize, without the \\?\ prefix Windows adds, which would never compare equal to anything a person typed
pub fn real(p: &Path) -> std::io::Result<PathBuf> {
    let r = std::fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        let s = r.as_os_str().to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if !rest.starts_with("UNC\\") {
                return Ok(PathBuf::from(rest.to_string()));
            }
        }
    }
    Ok(r)
}

// Whether p is root or inside it; Windows paths compare without regard to case
pub fn under(p: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let key = |c: Component| c.as_os_str().to_string_lossy().to_lowercase();
        let mut pc = p.components();
        root.components().all(|r| pc.next().is_some_and(|c| key(c) == key(r)))
    }
    #[cfg(unix)]
    {
        p.starts_with(root)
    }
}

// Scopes and displayed paths always use / so the same rules match them on every platform
pub fn slashed(p: &Path) -> String {
    let s = p.display().to_string();
    if cfg!(windows) {
        s.replace('\\', "/")
    } else {
        s
    }
}

pub fn tilde(p: &Path) -> String {
    let h = home();
    if under(p, &h) {
        let rest: PathBuf = p.components().skip(h.components().count()).collect();
        if rest.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~/{}", slashed(&rest));
    }
    slashed(p)
}

#[cfg(unix)]
fn is_absolute_text(raw: &str) -> bool {
    raw.starts_with('/')
}

// C:\ or C:/ only: drive-relative (C:x), rooted (\x), UNC and device paths are refused
#[cfg(windows)]
fn is_absolute_text(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

#[cfg(unix)]
const ABSOLUTE_HINT: &str = "Start it with / or ~/.";
#[cfg(windows)]
const ABSOLUTE_HINT: &str = "Start it with a drive, like C:/, or with ~/.";

fn expand(raw: &str) -> Result<PathBuf, String> {
    let home_rest = raw.strip_prefix("~/").or_else(|| if cfg!(windows) { raw.strip_prefix("~\\") } else { None });
    let p = if raw == "~" {
        home()
    } else if let Some(rest) = home_rest {
        home().join(rest)
    } else if is_absolute_text(raw) {
        PathBuf::from(raw)
    } else {
        return Err(format!("{raw} is not an absolute path. {ABSOLUTE_HINT}"));
    };
    if p.components().any(|c| c == Component::ParentDir) {
        return Err(format!("{raw} contains \"..\". Send the path without it."));
    }
    #[cfg(windows)]
    {
        // A colon past the drive names an alternate data stream; trailing dots and spaces are silently dropped by Windows
        for c in p.components() {
            let Component::Normal(n) = c else { continue };
            let name = n.to_string_lossy();
            if name.contains(':') || name.ends_with('.') || name.ends_with(' ') {
                return Err(format!("{raw} has a name Windows would read differently ({name}). Send the plain path."));
            }
        }
    }
    Ok(p)
}

pub fn resolve(raw: &str) -> Result<PathBuf, String> {
    let p = expand(raw)?;
    if let Ok(real) = real(&p) {
        return Ok(real);
    }
    let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else {
        return Err(format!("{raw} isn't a usable path."));
    };
    let parent = real(parent).map_err(|_| format!("The folder for {raw} doesn't exist."))?;
    Ok(parent.join(name))
}

// A bare drive (C:) is its root folder
fn drive_root(base: &str) -> String {
    if cfg!(windows) && base.len() == 2 && base.ends_with(':') {
        format!("{base}/")
    } else {
        base.to_string()
    }
}

pub fn normalise_scope(scope: &str) -> String {
    let (base, glob) = match scope.strip_suffix("/**") {
        Some(b) => (b, true),
        None => (scope, false),
    };
    let base = drive_root(if base.is_empty() { "/" } else { base });
    if scope == "*" || !(base.starts_with('~') || is_absolute_text(&base)) {
        return scope.to_string();
    }
    match expand(&base).ok().and_then(|p| real(&p).ok()) {
        Some(real) => {
            let t = tilde(&real);
            if glob {
                format!("{}/**", t.trim_end_matches('/'))
            } else {
                t
            }
        }
        None => scope.to_string(),
    }
}

pub fn is_env_file(name: &str) -> bool {
    let name = if cfg!(windows) { name.to_ascii_lowercase() } else { name.to_string() };
    name == ".env" || name.starts_with(".env.")
}

pub fn protected_label(p: &Path) -> Option<&'static str> {
    if p.file_name().and_then(|n| n.to_str()).is_some_and(is_env_file) {
        return Some(".env file");
    }
    let h = home();
    PROTECTED
        .iter()
        .map(|(rel, label)| (h.join(rel), *label))
        .chain(protected_system())
        .find(|(root, _)| under(p, root))
        .map(|(_, label)| label)
}

// The real place a grant scope points at; "*" and anything relative name none.
pub fn scope_path(scope: &str) -> Option<PathBuf> {
    expand(&drive_root(scope.strip_suffix("/**").unwrap_or(scope))).ok()
}

// Whether the scope names a protected place itself, rather than merely holding one.
pub fn scope_protects(scope: &str) -> bool {
    scope_path(scope).is_some_and(|p| protected_label(&p).is_some())
}

// "This folder" widens a file to its folder, which must not reach over a protected place: one click on a
// file in the home folder would otherwise carry the SSH keys and keychains with it.
pub fn can_widen(scope: &str) -> bool {
    let Some((parent, _)) = scope.rsplit_once('/') else { return false };
    let Some(folder) = scope_path(if parent.is_empty() { "/" } else { parent }) else { return false };
    !protected_roots().iter().any(|r| r.starts_with(&folder))
}

pub fn protected_roots() -> Vec<PathBuf> {
    let h = home();
    PROTECTED.iter().map(|(rel, _)| h.join(rel)).chain(protected_system().into_iter().map(|(p, _)| p)).collect()
}

fn scratch(p: &Path) -> bool {
    real(&std::env::temp_dir()).is_ok_and(|t| under(p, &t)) || cfg!(unix) && p.starts_with("/private/tmp")
}

fn file_need(p: &Path, access: &str, folder: bool) -> Need {
    let h = home();
    let label = protected_label(p);
    let inside = under(p, &h);
    let broad = under(&h, p);
    let risk = match (access, label) {
        (_, Some(_)) => Risk::High,
        ("write", _) if !inside && !scratch(p) => Risk::High,
        ("write", _) => Risk::Medium,
        _ if broad => Risk::Medium,
        _ => Risk::Low,
    };
    let scope = if folder { format!("{}/**", tilde(p).trim_end_matches('/')) } else { tilde(p) };
    Need { kind: Kind::Files, access: access.into(), scope, risk, protected_label: label.map(String::from) }
}

fn search_hint() -> String {
    search_path().iter().map(|p| slashed(p)).collect::<Vec<_>>().join(", ")
}

#[cfg(unix)]
pub fn find_program(name: &str) -> Result<PathBuf, String> {
    let found = if name.contains('/') {
        Some(expand(name)?)
    } else {
        search_path().iter().map(|d| d.join(name)).find(|p| is_executable(p))
    };
    let p = found.ok_or_else(|| format!("{name} isn't installed in {}.", search_hint()))?;
    let real = real(&p).map_err(|_| format!("{name} doesn't exist."))?;
    if !is_executable(&real) {
        return Err(format!("{name} isn't a program."));
    }
    Ok(real)
}

// Only .exe and .com start directly: CreateProcess quietly hands a .bat or .cmd to cmd.exe, which re-reads its arguments
#[cfg(windows)]
pub fn find_program(name: &str) -> Result<PathBuf, String> {
    let ext = |p: &Path| p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    let script = |p: &Path| matches!(ext(p).as_deref(), Some("bat" | "cmd" | "ps1" | "vbs" | "js" | "wsf" | "hta"));
    let refuse = || format!("{name} is a script. Run it through its interpreter, such as cmd /c or powershell -File.");
    if script(Path::new(name)) {
        return Err(refuse());
    }
    let found = if name.contains('/') || name.contains('\\') {
        Some(expand(name)?)
    } else {
        let names: Vec<String> = if ext(Path::new(name)).is_some() {
            vec![name.to_string()]
        } else {
            vec![format!("{name}.exe"), format!("{name}.com")]
        };
        search_path().iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| is_executable(p))
    };
    let p = found.ok_or_else(|| format!("{name} isn't installed in {}.", search_hint()))?;
    let real = real(&p).map_err(|_| format!("{name} doesn't exist."))?;
    if script(&real) {
        return Err(refuse());
    }
    if !is_executable(&real) {
        return Err(format!("{name} isn't a program."));
    }
    Ok(real)
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn is_executable(p: &Path) -> bool {
    let ext = p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    matches!(ext.as_deref(), Some("exe" | "com")) && std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

// macOS refuses to exec setuid/setgid programs inside any sandbox, so they can only run as the person, outside it
#[cfg(unix)]
fn is_setuid(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o6000 != 0)
}

#[cfg(windows)]
fn is_setuid(_: &Path) -> bool {
    false
}

fn program_base(program: &Path) -> String {
    let name = if cfg!(windows) { program.file_stem() } else { program.file_name() };
    let base = name.and_then(|n| n.to_str()).unwrap_or_default();
    let base = if cfg!(windows) { base.to_ascii_lowercase() } else { base.to_string() };
    base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').to_string()
}

pub fn run_as_you_need() -> Need {
    Need { kind: Kind::RunLevel, access: "as you".into(), scope: "*".into(), risk: Risk::Critical, protected_label: None }
}

// Running one command as administrator, outside the sandbox. Critical, so it is asked every time and never kept as a grant.
pub fn as_administrator_need() -> Need {
    Need { kind: Kind::AdminRights, access: "as administrator".into(), scope: "*".into(), risk: Risk::Critical, protected_label: None }
}

// Programs that would run a further command as someone else; an elevated command never starts through one
#[cfg(windows)]
const OTHER_ACCOUNTS: &[&str] = &["sudo", "runas", "psexec"];
#[cfg(unix)]
const OTHER_ACCOUNTS: &[&str] = &["sudo", "su", "doas", "login"];

fn check_elevation(prog: &Path) -> Result<(), String> {
    if OTHER_ACCOUNTS.contains(&program_base(prog).as_str()) {
        return Err(format!(
            "{} runs commands as another account, so Valet never starts it as administrator. Send the command itself with elevated: true.",
            prog.display()
        ));
    }
    Ok(())
}

fn program_needs(program: &Path, argv: &[String]) -> Vec<Need> {
    let base = program_base(program);
    let base = base.as_str();
    let scope = slashed(program);
    if ADMIN.contains(&base) {
        return vec![Need { kind: Kind::AdminRights, access: "elevate".into(), scope, risk: Risk::Critical, protected_label: None }];
    }
    let risk = if INTERPRETERS.contains(&base) { Risk::High } else { Risk::Medium };
    let mut needs = vec![Need { kind: Kind::Programs, access: "run".into(), scope, risk, protected_label: None }];
    let sub = argv.get(1).map(String::as_str).unwrap_or_default();
    let online = NETWORK.contains(&base)
        || NETWORK_SUBCOMMANDS.iter().any(|(p, subs)| *p == base && subs.contains(&sub));
    if online {
        needs.push(network_need());
    }
    needs
}

// A permission the agent proposes is rated here from its scope; the agent's own label can only raise it.
pub fn rate(mut n: Need) -> Need {
    let local = match n.kind {
        Kind::Files if n.access != "read" && n.access != "write" => Risk::High,
        Kind::Files => {
            let folder = n.scope.ends_with("/**");
            let base = n.scope.strip_suffix("/**").map(|b| if b.is_empty() { "/" } else { b }).unwrap_or(&n.scope);
            match resolve(base) {
                Ok(p) => {
                    let f = file_need(&p, &n.access, folder);
                    n.protected_label = f.protected_label.or(n.protected_label);
                    f.risk
                }
                Err(_) => Risk::High,
            }
        }
        Kind::Programs if n.scope.contains('*') => Risk::High,
        Kind::Programs => resolve(&n.scope).map_or(Risk::High, |p| max_risk(&program_needs(&p, &[]))),
        Kind::Network => Risk::High,
        Kind::AdminRights | Kind::RunLevel => Risk::Critical,
        Kind::Environment => Risk::Medium,
        Kind::Processes => Risk::Low,
    };
    n.risk = n.risk.max(local);
    n
}

pub fn network_need() -> Need {
    Need { kind: Kind::Network, access: "connect".into(), scope: "*".into(), risk: Risk::High, protected_label: None }
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+~".contains(c)) {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub fn literal(argv: &[String]) -> String {
    argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

// Reading about a job or stopping one is the session's own business: nothing on the computer is touched to do it
pub fn job_of(r: &Request) -> Option<&str> {
    match r {
        Request::JobStatus { job_id } | Request::ReadJobOutput { job_id, .. } | Request::WaitForJob { job_id, .. } | Request::StopJob { job_id } => Some(job_id),
        _ => None,
    }
}

pub fn plan(request: Request) -> Result<Plan, String> {
    if let Request::StartJob { command, cwd, network } = &request {
        let mut p = plan(Request::RunCommand { command: command.clone(), cwd: cwd.clone(), network: *network, unsandboxed: false, elevated: false })?;
        if p.unsandboxed {
            return Err(format!("{} only runs outside the sandbox, and a background job always runs inside it. Use run_command.", p.literal));
        }
        // it keeps running after the person has said yes, so it is rated a step higher than the same command once
        p.risk = match p.risk {
            Risk::Low => Risk::Medium,
            _ => Risk::High,
        };
        p.request = request;
        return Ok(p);
    }
    if matches!(request, Request::ListJobs {}) || job_of(&request).is_some() {
        let literal = job_of(&request).map(String::from).unwrap_or_else(|| "list_jobs".into());
        return Ok(Plan { request, literal, program: None, cwd: None, path: None, needs: vec![], risk: Risk::Low, unsandboxed: false, elevated: false });
    }
    let mut program = None;
    let mut cwd = None;
    let mut path = None;
    let mut outside = false;
    let (literal, needs) = match &request {
        Request::RunCommand { command, cwd: dir, network, unsandboxed, elevated } => {
            let first = command.first().ok_or("The command is empty.")?;
            let prog = find_program(first)?;
            if *elevated {
                check_elevation(&prog)?;
            }
            let setuid = is_setuid(&prog);
            outside = *unsandboxed || setuid || *elevated;
            if outside && !*elevated && ADMIN.contains(&program_base(&prog).as_str()) {
                let next = if cfg!(windows) {
                    "If it needs administrator rights, send it again with elevated: true; the person confirms that with Windows Hello and then the Windows administrator prompt."
                } else {
                    "If it needs administrator rights, send it again with elevated: true; the person confirms that with Touch ID and then the macOS administrator prompt."
                };
                return Err(format!(
                    "{} manages admin settings, and Valet runs it only inside the sandbox, never outside it as the person. {next}",
                    prog.display()
                ));
            }
            let mut needs = if *elevated {
                vec![as_administrator_need()]
            } else if outside {
                vec![run_as_you_need()]
            } else {
                program_needs(&prog, command)
            };
            if *network && !outside && !needs.iter().any(|n| n.kind == Kind::Network) {
                needs.push(network_need());
            }
            if let Some(dir) = dir {
                let d = resolve(dir)?;
                if !d.is_dir() {
                    return Err(format!("{dir} isn't a folder."));
                }
                if !outside {
                    needs.push(file_need(&d, "read", true));
                }
                cwd = Some(d);
            }
            program = Some(prog);
            (literal(command), needs)
        }
        Request::ReadFile { path: raw, .. } | Request::TailLog { path: raw, .. } => {
            let p = resolve(raw)?;
            if !p.is_file() {
                return Err(format!("{raw} isn't a file."));
            }
            let need = file_need(&p, "read", false);
            path = Some(p);
            (need.scope.clone(), vec![need])
        }
        Request::WriteFile { path: raw, .. } => {
            let p = resolve(raw)?;
            if p.is_dir() {
                return Err(format!("{raw} is a folder."));
            }
            let need = file_need(&p, "write", false);
            path = Some(p);
            (need.scope.clone(), vec![need])
        }
        Request::ListDir { path: raw } => {
            let p = resolve(raw)?;
            if !p.is_dir() {
                return Err(format!("{raw} isn't a folder."));
            }
            let need = file_need(&p, "read", false);
            path = Some(p);
            (need.scope.clone(), vec![need])
        }
        Request::ListProcesses {} => (
            "list_processes".into(),
            vec![Need { kind: Kind::Processes, access: "list".into(), scope: "all".into(), risk: Risk::Low, protected_label: None }],
        ),
        _ => return Err("The request is malformed.".into()),
    };
    let risk = max_risk(&needs);
    let elevated = matches!(request, Request::RunCommand { elevated: true, .. });
    Ok(Plan { request, literal, program, cwd, path, needs, risk, unsandboxed: outside, elevated })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposed(kind: Kind, access: &str, scope: &str, risk: Risk) -> Need {
        Need { kind, access: access.into(), scope: scope.into(), risk, protected_label: None }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn rates_a_proposed_permission_from_its_scope_not_the_agents_label() {
        let rated = |k, a, s| rate(proposed(k, a, s, Risk::Low)).risk;
        assert_eq!(rated(Kind::Programs, "run", "/bin/zsh"), Risk::High);
        assert_eq!(rated(Kind::Programs, "run", "/usr/bin/*"), Risk::High);
        assert_eq!(rated(Kind::Programs, "run", "zsh"), Risk::High, "a bare name can't be checked");
        assert_eq!(rated(Kind::Programs, "run", "/usr/bin/uname"), Risk::Medium);
        assert_eq!(rated(Kind::Files, "write", "/usr/local/**"), Risk::High);
        assert_eq!(rated(Kind::Files, "delete", "~/Documents/**"), Risk::High);
        assert_eq!(rated(Kind::Files, "read", "*"), Risk::High);
        assert_eq!(rated(Kind::Network, "connect", "*"), Risk::High);
        assert_eq!(rated(Kind::AdminRights, "elevate", "/usr/bin/sudo"), Risk::Critical);
        assert_eq!(rated(Kind::Files, "read", "~/Library/Logs/AcmeApp/**"), Risk::Low);
        let keys = rate(proposed(Kind::Files, "read", "~/.ssh/**", Risk::Low));
        assert_eq!((keys.risk, keys.protected_label.as_deref()), (Risk::High, Some("SSH keys")));
    }

    #[test]
    fn keeps_a_higher_label_from_the_agent() {
        assert_eq!(rate(proposed(Kind::Processes, "list", "all", Risk::Medium)).risk, Risk::Medium);
    }

    #[test]
    fn rejects_relative_and_parent_paths() {
        assert!(resolve("notes.txt").is_err());
        assert!(resolve("~/Documents/../.ssh/id_rsa").is_err());
    }

    #[test]
    fn flags_protected_places() {
        let h = home();
        assert_eq!(protected_label(&h.join(".ssh/id_ed25519")), Some("SSH keys"));
        assert_eq!(protected_label(&h.join("code/app/.env.local")), Some(".env file"));
        assert_eq!(protected_label(&h.join(".sshx/notes")), None);
        assert_eq!(protected_label(&h.join("Library/Logs/x.log")), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_folder_grant_may_not_reach_over_a_protected_place() {
        assert!(can_widen("~/Documents/notes.txt"));
        assert!(!can_widen("~/notes.txt"), "widening to ~ would open the SSH keys");
        assert!(!can_widen("~/Library/Application Support/acme.json"), "widening would open the browser data");
        assert!(!can_widen("/private/etc/hosts"), "widening would open sudoers");
        assert!(!can_widen("*"));
    }

    #[test]
    fn a_scope_protects_only_the_place_itself() {
        assert!(scope_protects("~/.ssh/**"));
        assert!(scope_protects("~/code/app/.env"));
        assert!(!scope_protects("~/**"));
        assert!(!scope_protects("*"));
    }

    #[test]
    fn writing_a_protected_file_is_high_risk() {
        let n = file_need(&home().join(".aws/credentials"), "write", false);
        assert_eq!(n.risk, Risk::High);
        assert_eq!(n.scope, "~/.aws/credentials");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_shell_is_high_risk_and_admin_tools_are_critical() {
        let p = plan(Request::RunCommand { command: vec!["sh".into(), "-c".into(), "ls".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
        assert_eq!(p.risk, Risk::High);
        let p = plan(Request::RunCommand { command: vec!["launchctl".into(), "list".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
        assert_eq!(p.risk, Risk::Critical);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn setuid_programs_need_running_as_the_person() {
        for prog in ["/bin/ps", "/usr/bin/top"] {
            let p = plan(Request::RunCommand { command: vec![prog.into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
            assert!(p.unsandboxed, "{prog}");
            assert_eq!(p.needs, vec![run_as_you_need()]);
            assert_eq!(p.risk, Risk::Critical);
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn setuid_admin_tools_are_turned_back_before_anyone_is_asked() {
        for (prog, unsandboxed) in [("/usr/bin/sudo", false), ("/bin/launchctl", true)] {
            let e = plan(Request::RunCommand { command: vec![prog.into()], cwd: None, network: false, unsandboxed, elevated: false }).unwrap_err();
            assert!(e.contains("never outside"), "{e}");
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn an_elevated_command_on_macos_asks_only_for_administrator_rights() {
        for command in [vec!["/bin/launchctl", "print", "system"], vec!["/usr/bin/top", "-l", "1"], vec!["/bin/ls", "/var/db"]] {
            let command: Vec<String> = command.iter().map(|s| s.to_string()).collect();
            let p = plan(Request::RunCommand { command: command.clone(), cwd: Some("/usr/share".into()), network: true, unsandboxed: false, elevated: true }).unwrap();
            assert!(p.elevated && p.unsandboxed, "{command:?}");
            assert_eq!(p.needs, vec![as_administrator_need()], "{command:?}");
            assert_eq!(crate::policy::scopes_for(p.risk, &p.needs), vec![crate::policy::Scope::Once, crate::policy::Scope::Check]);
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn an_elevated_command_on_macos_never_starts_through_another_account() {
        for prog in ["/usr/bin/sudo", "/usr/bin/su", "/usr/bin/login"] {
            let e = plan(Request::RunCommand { command: vec![prog.into(), "ls".into()], cwd: None, network: false, unsandboxed: false, elevated: true }).unwrap_err();
            assert!(e.contains("another account"), "{e}");
        }
        let e = plan(Request::RunCommand { command: vec!["/bin/launchctl".into()], cwd: None, network: false, unsandboxed: true, elevated: false }).unwrap_err();
        assert!(e.contains("elevated: true") && e.contains("Touch ID"), "{e}");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn an_unsandboxed_command_asks_only_for_running_as_the_person() {
        let p = plan(Request::RunCommand { command: vec!["/usr/bin/curl".into()], cwd: Some("/usr/share".into()), network: true, unsandboxed: true, elevated: false }).unwrap();
        assert!(p.unsandboxed);
        assert_eq!(p.needs, vec![run_as_you_need()]);
        let args = serde_json::json!({ "command": ["ls"], "unsandboxed": true });
        assert!(matches!(Request::parse("run_command", &args), Ok(Request::RunCommand { unsandboxed: true, .. })));
    }

    #[test]
    fn empty_args_parse_whether_object_array_or_null() {
        for args in [serde_json::json!({}), serde_json::json!([]), Value::Null] {
            assert!(matches!(Request::parse("list_processes", &args), Ok(Request::ListProcesses {})));
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn network_programs_need_the_network() {
        let p = plan(Request::RunCommand { command: vec!["/usr/bin/curl".into(), "https://example.com".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
        assert!(p.needs.iter().any(|n| n.kind == Kind::Network));
        let p = plan(Request::RunCommand { command: vec!["git".into(), "status".into()], cwd: None, network: false, unsandboxed: false, elevated: false });
        if let Ok(p) = p {
            assert!(!p.needs.iter().any(|n| n.kind == Kind::Network));
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_working_folder_needs_reading_it() {
        let p = plan(Request::RunCommand { command: vec!["ls".into()], cwd: Some("/usr/share".into()), network: false, unsandboxed: false, elevated: false }).unwrap();
        assert!(p.needs.iter().any(|n| n.kind == Kind::Files && n.scope == "/usr/share/**"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn scopes_normalise_to_the_real_path() {
        assert_eq!(normalise_scope("/tmp/**"), "/private/tmp/**");
        assert_eq!(normalise_scope("*"), "*");
        assert_eq!(normalise_scope("api.acme.com:443"), "api.acme.com:443");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_command_that_says_it_needs_the_network_asks_for_it() {
        let p = plan(Request::RunCommand { command: vec!["sh".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
        assert!(!p.needs.iter().any(|n| n.kind == Kind::Network));
        let p = plan(Request::RunCommand { command: vec!["sh".into()], cwd: None, network: true, unsandboxed: false, elevated: false }).unwrap();
        assert_eq!(p.needs.iter().filter(|n| n.kind == Kind::Network).count(), 1);
        assert_eq!(p.risk, Risk::High);
        let args = serde_json::json!({ "command": ["sh", "-c", "git fetch"], "network": true });
        assert!(matches!(Request::parse("run_command", &args), Ok(Request::RunCommand { network: true, .. })));
        let args = serde_json::json!({ "command": ["sh"] });
        assert!(matches!(Request::parse("run_command", &args), Ok(Request::RunCommand { network: false, .. })));
    }

    #[test]
    fn quotes_arguments_for_display() {
        assert_eq!(literal(&["log".into(), "show".into(), "process == \"x\"".into()]), "log show 'process == \"x\"'");
    }

    #[cfg(windows)]
    mod windows {
        use super::*;

        fn system32() -> String {
            slashed(&real(&PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32")).unwrap())
        }

        #[test]
        fn refuses_paths_windows_reads_differently() {
            for raw in ["C:notes.txt", "\\Windows", "\\\\server\\share\\x", "\\\\?\\C:\\x", "~/notes.txt:secret", "~/notes.txt.", "~/x /y"] {
                assert!(resolve(raw).is_err(), "{raw} was accepted");
            }
            assert!(resolve("~\\..\\x").is_err());
        }

        #[test]
        fn scopes_use_forward_slashes_and_the_real_case() {
            let sys = system32();
            assert!(!sys.contains('\\'), "{sys}");
            assert_eq!(normalise_scope(&format!("{}/**", sys.to_uppercase())), format!("{sys}/**"));
            assert_eq!(normalise_scope("~"), "~");
            assert_eq!(normalise_scope("api.acme.com:443"), "api.acme.com:443");
            assert!(scope_path(&format!("{sys}/**")).unwrap().is_dir());
        }

        #[test]
        fn protected_places_match_whatever_the_case() {
            let h = home();
            assert_eq!(protected_label(&h.join(".SSH").join("id_ed25519")), Some("SSH keys"));
            assert_eq!(protected_label(&h.join("AppData\\Roaming\\Microsoft\\Protect\\x")), Some("Windows encryption keys"));
            assert_eq!(protected_label(&h.join("code\\.ENV")), Some(".env file"));
            assert_eq!(protected_label(&h.join("AppData\\Local\\Temp\\x.log")), None);
        }

        #[test]
        fn finds_programs_by_name_and_refuses_scripts() {
            let p = plan(Request::RunCommand { command: vec!["whoami".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
            assert_eq!(p.needs[0].scope, format!("{}/whoami.exe", system32()));
            assert_eq!(p.risk, Risk::Medium);
            assert!(find_program("build.cmd").unwrap_err().contains("script"));
            assert!(find_program("C:/Windows/System32/notreal.exe").is_err());
        }

        #[test]
        fn shells_are_high_risk_and_admin_tools_are_critical() {
            let p = plan(Request::RunCommand { command: vec!["cmd".into(), "/c".into(), "dir".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
            assert_eq!(p.risk, Risk::High);
            let p = plan(Request::RunCommand { command: vec!["reg".into(), "query".into(), "HKCU".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
            assert_eq!(p.risk, Risk::Critical);
            let p = plan(Request::RunCommand { command: vec!["curl".into(), "https://example.com".into()], cwd: None, network: false, unsandboxed: false, elevated: false }).unwrap();
            assert!(p.needs.iter().any(|n| n.kind == Kind::Network));
        }

        fn elevated(command: &[&str], cwd: Option<&str>, network: bool) -> Result<Plan, String> {
            let command = command.iter().map(|s| s.to_string()).collect();
            plan(Request::RunCommand { command, cwd: cwd.map(String::from), network, unsandboxed: false, elevated: true })
        }

        #[test]
        fn an_elevated_command_asks_only_for_administrator_rights_at_critical_risk() {
            for command in [&["reg", "query", "HKLM\\SOFTWARE"][..], &["whoami", "/groups"], &["powershell", "-NoProfile", "-Command", "Get-Service"]] {
                let p = elevated(command, Some("C:/Windows"), true).unwrap();
                assert!(p.elevated && p.unsandboxed, "{command:?}");
                assert_eq!(p.needs, vec![as_administrator_need()], "nothing to grant inside a sandbox it never enters: {command:?}");
                assert_eq!(p.risk, Risk::Critical);
                assert_eq!(crate::policy::scopes_for(p.risk, &p.needs), vec![crate::policy::Scope::Once, crate::policy::Scope::Check]);
            }
            let args = serde_json::json!({ "command": ["reg"], "elevated": true });
            assert!(matches!(Request::parse("run_command", &args), Ok(Request::RunCommand { elevated: true, .. })));
            let args = serde_json::json!({ "command": ["reg"] });
            assert!(matches!(Request::parse("run_command", &args), Ok(Request::RunCommand { elevated: false, .. })), "never elevated unless asked");
        }

        #[test]
        fn an_elevated_command_never_starts_through_another_account() {
            assert!(elevated(&["runas", "/user:Administrator", "cmd"], None, false).unwrap_err().contains("another account"));
            let sudo = PathBuf::from(system32()).join("sudo.exe");
            if sudo.exists() {
                assert!(elevated(&["sudo", "cmd"], None, false).unwrap_err().contains("another account"));
            }
        }

        #[test]
        fn admin_tools_outside_the_sandbox_point_at_elevated_not_as_you() {
            let e = plan(Request::RunCommand { command: vec!["reg".into()], cwd: None, network: false, unsandboxed: true, elevated: false }).unwrap_err();
            assert!(e.contains("never outside") && e.contains("elevated: true"), "{e}");
        }

        #[test]
        fn writing_outside_home_and_temp_is_high_risk() {
            let n = file_need(Path::new("C:\\Windows\\System32\\drivers\\etc\\hosts"), "write", false);
            assert_eq!(n.risk, Risk::High);
            let t = real(&std::env::temp_dir()).unwrap().join("x.txt");
            assert_eq!(file_need(&t, "write", false).risk, Risk::Medium);
            assert_eq!(file_need(&home(), "read", true).risk, Risk::Medium);
        }
    }
}
