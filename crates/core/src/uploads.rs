//! Which files of this machine may leave it with a request, or sign it in.
//!
//! A request is text that an import, a sync or a script can write, and it can name any
//! file. So naming one isn't enough: the file is in the workspace's own `files` folder, or
//! its user let it go to that host, on this machine.

use std::collections::BTreeSet;
use std::fs::{File, Metadata};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use crate::i18n::{fill, n_, t, tf};
use crate::model::{Body, Request};

/// Hosts, each with a file it may get.
type Pairs = BTreeSet<(String, PathBuf)>;

struct Allowed {
    pairs: Pairs,
    /// `--files`: what is in these may go to any host.
    dirs: Vec<PathBuf>,
    /// Requests, each with a file chosen for it in the window, as the body names it.
    picked: BTreeSet<(PathBuf, String)>,
}

impl Allowed {
    /// Its user has sent or chosen the file at `path`, wherever it went, or another one on
    /// that share.
    fn known(&self, path: &str) -> bool {
        let there = share(path);
        let known = |f: &str| f == path || there.is_some() && share(f) == there;
        let mut sent = self.pairs.iter().filter_map(|(_, f)| f.to_str());
        sent.any(known) || self.picked.iter().any(|(_, f)| known(f))
    }
}

static ALLOWED: Mutex<Allowed> = Mutex::new(Allowed {
    pairs: BTreeSet::new(),
    dirs: Vec::new(),
    picked: BTreeSet::new(),
});

/// What the workspace keeps (`allow` wrote it) holds in this process too.
pub fn import(json: &str) {
    let pairs: Pairs = serde_json::from_str(json).unwrap_or_default();
    ALLOWED.lock().unwrap().pairs.extend(pairs);
}

/// Lets `files` go to `host`; `kept` with them added, to keep.
pub fn allow(kept: &str, host: &str, files: &[PathBuf]) -> Result<String, String> {
    let mut pairs: Pairs = serde_json::from_str(kept).unwrap_or_default();
    pairs.extend(files.iter().map(|f| (host.to_owned(), f.clone())));
    let json = serde_json::to_string(&pairs).map_err(|e| e.to_string());
    ALLOWED.lock().unwrap().pairs.extend(pairs);
    json
}

/// As in a process started after `file` was let go somewhere.
#[cfg(test)]
pub fn forget(file: &Path) {
    ALLOWED.lock().unwrap().pairs.retain(|(_, f)| f != file);
}

pub fn allow_dir(dir: &Path) -> Result<(), String> {
    let real = (dir.canonicalize()).map_err(|e| format!("{}: {e}", dir.display()))?;
    ALLOWED.lock().unwrap().dirs.push(real);
    Ok(())
}

/// The user chose or dropped `file` for `request`: it may go where that is sent next.
pub fn picked(request: &Path, file: &str) {
    let pair = (request.to_owned(), file.to_owned());
    ALLOWED.lock().unwrap().picked.insert(pair);
}

/// The host `sent`, the resolved `request`, goes to, and the files just picked for it.
pub fn chosen(request: &Path, sent: &Request) -> Option<(String, Vec<PathBuf>)> {
    let host = goes_to(sent).ok()?;
    let mut allowed = ALLOWED.lock().unwrap();
    let files: Vec<PathBuf> = (files(sent).into_iter())
        .filter(|f| (allowed.picked).remove(&(request.to_owned(), (*f).to_owned())))
        .filter_map(|f| real(f).ok())
        .collect();
    (!files.is_empty()).then_some((host, files))
}

fn goes_to(req: &Request) -> Result<String, String> {
    match req.method.as_str() {
        "NATS" => crate::nats::server(&req.url),
        _ => host(&req.url),
    }
}

/// Where `url` goes: its host, with the port unless it's the usual one.
pub fn host(url: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(&crate::http::wire_url(url)).map_err(|e| e.to_string())?;
    let host = url.host_str().ok_or("the URL has no host")?;
    Ok(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// The files `req` uses, as it names them: its body's, or a NATS connection's login.
fn files(req: &Request) -> Vec<&str> {
    if req.method == "NATS" {
        let creds = req.settings.nats_creds.as_str();
        return Some(creds).filter(|c| !c.is_empty()).into_iter().collect();
    }
    match &req.body {
        Body::File { path } if !path.trim().is_empty() => vec![path],
        Body::Multipart { parts } => parts.iter().filter_map(|p| p.upload()).collect(),
        _ => Vec::new(),
    }
}

/// How many files the body of `req` names, as saved: in rows switched off too.
pub fn named(req: &Request) -> usize {
    let is_path = |path: &&str| !path.trim().is_empty();
    match &req.body {
        Body::File { path } => Some(path.as_str()).filter(is_path).iter().count(),
        Body::Multipart { parts } => (parts.iter())
            .filter_map(|p| p.value.strip_prefix('@'))
            .filter(is_path)
            .count(),
        _ => 0,
    }
}

/// `\\server\share`, `\\?\…`, `\\.\pipe\…`: on Windows only asking about one makes a
/// connection there, with this user's name and password hash.
pub fn remote(path: &str) -> bool {
    let slash = |i| matches!(path.as_bytes().get(i), Some(b'/' | b'\\'));
    slash(0) && slash(1) || path.starts_with(r"\??\")
}

/// The `server/share` that `path` is on; `\\?\…` and `\\.\…` name none.
fn share(path: &str) -> Option<String> {
    match path.splitn(5, ['/', '\\']).collect::<Vec<_>>()[..] {
        ["", "", "?" | ".", ..] => None,
        ["", "", server, share, ..] => Some(format!("{server}/{share}").to_lowercase()),
        _ => None,
    }
}

/// The file `path` stands for, links and `..` followed; a network path as it's written.
fn real(path: &str) -> Result<PathBuf, String> {
    match remote(path) {
        true => Ok(path.into()),
        false => std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}")),
    }
}

const REMOTE: &str = n_("A file on the network is only used once it's picked in the window: {}");

enum Refused {
    /// The user may still let this one go there.
    Ask(PathBuf),
    No(String),
}

/// The file to open for `path` when sent to `host`. `own` is the workspace's `files`.
fn check(path: &str, host: &str, own: &Path) -> Result<PathBuf, Refused> {
    let file = real(path).map_err(Refused::No)?;
    let allowed = ALLOWED.lock().unwrap();
    if allowed.pairs.contains(&(host.to_owned(), file.clone())) {
        return Ok(file);
    }
    if remote(path) {
        return Err(match allowed.known(path) {
            true => Refused::Ask(file),
            false => Refused::No(fill(REMOTE, &[&path])),
        });
    }
    // A cloned or synced workspace may bring a link in its place.
    let own = (own.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .then(|| own.canonicalize().ok())
        .flatten();
    match own.iter().chain(&allowed.dirs).any(|d| file.starts_with(d)) {
        true => Ok(file),
        false => Err(Refused::Ask(file)),
    }
}

/// Paths in requests are relative to the workspace, which is the working directory.
const OWN: &str = "files";

/// The only place a file is opened for the host it goes to.
pub fn open(path: &str, host: &str) -> Result<File, String> {
    match check(path, host, OWN.as_ref()) {
        Ok(file) => File::open(&file).map_err(|e| format!("{path}: {e}")),
        Err(Refused::Ask(file)) => Err(refusal(&file, host)),
        Err(Refused::No(e)) => Err(e),
    }
}

/// Says no to a file or folder on a share its user has picked nothing on. For whatever is
/// read because a request, or the workspace's database, names it.
pub fn reach(path: &str) -> Result<(), String> {
    match remote(path) && !ALLOWED.lock().unwrap().known(path) {
        true => Err(fill(t(REMOTE), &[&path])),
        false => Ok(()),
    }
}

/// A file that could be sent, without opening it; else what to say in its place.
pub fn look(path: &str) -> Result<Metadata, String> {
    reach(path)?;
    (std::fs::metadata(path).ok())
        .filter(Metadata::is_file)
        .ok_or_else(|| tf("File not found: {}", &[&path]))
}

fn refusal(file: &Path, host: &str) -> String {
    format!(
        "{} isn't allowed for {host}: the request names it, and nobody let it go there. \
         Send or connect once in apitool's window, which asks; or put the file in the \
         workspace's files folder; or start apitool-cli with --files <its folder>.",
        shown(file)
    )
}

/// Without the `\\?\` that Windows' real paths begin with.
pub fn shown(file: &Path) -> String {
    let file = file.display().to_string();
    match file.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => file.strip_prefix(r"\\?\").unwrap_or(&file).to_owned(),
    }
}

/// A send waiting to hear whether `files` may go to `host`; dropped, that's a no.
pub struct Ask {
    pub host: String,
    pub files: Vec<PathBuf>,
    reply: oneshot::Sender<()>,
}

impl Ask {
    /// Nobody waits any more, or the files were let go meanwhile.
    pub fn over(&self) -> bool {
        let allowed = ALLOWED.lock().unwrap();
        let known = |f: &PathBuf| allowed.pairs.contains(&(self.host.clone(), f.clone()));
        self.reply.is_closed() || self.files.iter().all(known)
    }

    pub fn yes(self) {
        let _ = self.reply.send(());
    }
}

/// Who a send asks. One per run: what it refused isn't asked again in its next iteration.
#[derive(Clone)]
pub struct Asker(Arc<Asked>);

struct Asked {
    ask: Box<dyn Fn(Ask) + Send + Sync>,
    refused: Mutex<Pairs>,
    /// Translated where the asker is made: a runtime's threads speak English.
    no: &'static str,
}

tokio::task_local! {
    static ASKER: Asker;
}

impl Asker {
    pub fn new(ask: impl Fn(Ask) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Asked {
            ask: Box::new(ask),
            refused: Mutex::default(),
            no: t("Stopped: {} isn't allowed for {}"),
        }))
    }

    /// The sends in `work` ask this one.
    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        ASKER.scope(self, work).await
    }
}

/// Asks about the files `req`, resolved, uses that may not go to its host yet.
pub async fn permit(req: &Request) -> Result<(), String> {
    // Without a host it isn't sent either, and says so itself.
    let Ok(host) = goes_to(req) else {
        return Ok(());
    };
    let mut unknown = Vec::new();
    for path in files(req) {
        match check(path, &host, OWN.as_ref()) {
            Ok(_) => {}
            Err(Refused::Ask(file)) => unknown.push(file),
            Err(Refused::No(e)) => return Err(e),
        }
    }
    let Some(first) = unknown.first() else {
        return Ok(());
    };
    let Ok(Asker(asker)) = ASKER.try_with(Clone::clone) else {
        return Err(refusal(first, &host));
    };
    let no = fill(asker.no, &[&shown(first), &host]);
    let pairs = || unknown.iter().map(|f| (host.clone(), f.clone()));
    if pairs().any(|p| asker.refused.lock().unwrap().contains(&p)) {
        return Err(no);
    }
    let (reply, answer) = oneshot::channel();
    (asker.ask)(Ask {
        host: host.clone(),
        files: unknown.clone(),
        reply,
    });
    if answer.await.is_err() {
        asker.refused.lock().unwrap().extend(pairs());
        return Err(no);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::KeyValue;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("apitool-up-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("files")).unwrap();
        shown(&dir.canonicalize().unwrap()).into()
    }

    fn asks(path: &Path, host: &str, own: &Path) -> bool {
        match check(&path.display().to_string(), host, own) {
            Ok(_) => false,
            Err(Refused::Ask(file)) => {
                assert_eq!(file, path.canonicalize().unwrap(), "the file it really is");
                true
            }
            Err(Refused::No(e)) => panic!("{e}"),
        }
    }

    /// Only what is really inside `files` goes without a question: not by `..`, not
    /// through a link in it, and not when `files` itself is a link, as a cloned workspace
    /// may bring.
    #[test]
    fn regression_fb20261231a_only_the_workspaces_own_files_go_unasked() {
        let dir = dir("own");
        let own = dir.join("files");
        std::fs::write(own.join("a.txt"), "a").unwrap();
        std::fs::write(dir.join("secret"), "s").unwrap();
        assert!(!asks(&own.join("a.txt"), "h.test", &own));
        assert!(asks(&dir.join("secret"), "h.test", &own));
        assert!(asks(&own.join("../secret"), "h.test", &own));
        std::fs::create_dir(dir.join("files-not")).unwrap();
        std::fs::write(dir.join("files-not/b"), "b").unwrap();
        assert!(asks(&dir.join("files-not/b"), "h.test", &own));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(dir.join("secret"), own.join("link")).unwrap();
            assert!(asks(&own.join("link"), "h.test", &own));
            symlink(&dir, dir.join("linked")).unwrap();
            assert!(asks(
                &dir.join("linked/secret"),
                "h.test",
                &dir.join("linked")
            ));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Yes is for the file and that host; another host, or port, is another question.
    #[test]
    fn regression_fb20261231a_a_file_is_allowed_for_one_host() {
        let dir = dir("pair");
        let file = dir.join("a");
        std::fs::write(&file, "a").unwrap();
        let own = dir.join("files");
        let of = |url| host(url).unwrap();
        let real = file.canonicalize().unwrap();
        let kept = allow("", &of("https://One.test/up"), &[real]).unwrap();
        assert!(!asks(&file, &of("one.test/other?x"), &own));
        for other in [
            "https://two.test",
            "https://one.test:8443",
            "https://one.test.two.test",
        ] {
            assert!(asks(&file, &of(other), &own), "{other}");
        }
        // `user@` doesn't pass for the host.
        assert_eq!(of("https://one.test@two.test/"), "two.test");
        let kept: Pairs = serde_json::from_str(&kept).unwrap();
        assert_eq!(kept.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On Windows, asking whether `\\server\share\x` exists already hands the server this
    /// user's password hash: such a path is refused as text, however its slashes lean.
    #[test]
    fn regression_fb20261231a_a_network_path_is_refused_unasked() {
        let own = Path::new("files");
        for path in [
            r"\\evil.test\share\x",
            "//evil.test/share/x",
            r"/\evil.test\share",
            r"\\?\UNC\evil.test\share\x",
            r"\\.\pipe\x",
            r"\??\UNC\evil.test\share\x",
        ] {
            assert!(remote(path), "{path}");
            assert!(matches!(check(path, "h.test", own), Err(Refused::No(_))));
            assert!(look(path).is_err_and(|e| e.contains("network")), "{path}");
        }
        for path in ["/etc/hosts", r"C:\a\b", "files/a", r"\a", "", "/"] {
            assert!(!remote(path), "{path}");
        }
        // One the user picked is known: a redirected home on a VDI is such a path.
        let (request, file) = (Path::new("r.toml"), r"\\home.test\me\a.txt");
        picked(request, file);
        let sent = Request {
            url: "http://h.test/".into(),
            body: Body::File { path: file.into() },
            ..Default::default()
        };
        let (host, files) = chosen(request, &sent).unwrap();
        allow("", &host, &files).unwrap();
        assert!(check(file, "h.test", own).is_ok());
        assert!(matches!(
            check(file, "other.test", own),
            Err(Refused::Ask(_))
        ));
    }

    /// A row is a file by what was typed: a variable's value that starts with `@`, which a
    /// server may have sent, stays text.
    #[test]
    fn regression_fb20261231a_a_variable_makes_no_file() {
        let req = Request {
            body: Body::Multipart {
                parts: vec![
                    KeyValue::new("typed", "@{{path}}"),
                    KeyValue::new("filled", "{{token}}"),
                ],
            },
            ..Default::default()
        };
        let vars = [("path", "a.png"), ("token", "@/etc/passwd")];
        let vars = vars.map(|(k, v)| (k.to_owned(), v.to_owned())).into();
        assert_eq!(files(&req.resolved(&vars).0), ["a.png"]);
    }

    /// The question names the server a NATS request connects to, by async-nats' own rules:
    /// without a scheme or a port too, whatever is before an `@`.
    #[test]
    fn regression_fb20261231g_nats_asks_about_the_server_it_connects_to() {
        let dir = dir("nats");
        let creds = dir.join("team.creds");
        std::fs::write(&creds, "x").unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (url, server) in [
            ("nats://One.test", "one.test:4222"),
            (" one.test ", "one.test:4222"),
            ("tls://one.test:4222", "one.test:4222"),
            ("one.test:5222", "one.test:5222"),
            ("nats://one.test@two.test", "two.test:4222"),
            ("nats://[::1]", "[::1]:4222"),
        ] {
            let req = Request {
                method: "NATS".into(),
                url: url.into(),
                settings: crate::model::Settings {
                    nats_creds: creds.display().to_string(),
                    ..Default::default()
                },
                ..Default::default()
            };
            let asked = Arc::new(Mutex::new(String::new()));
            let host = asked.clone();
            let asker = Asker::new(move |ask| *host.lock().unwrap() = ask.host.clone());
            let _ = rt.block_on(asker.scope(permit(&req)));
            assert_eq!(*asked.lock().unwrap(), server, "{url}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A no holds for the rest of the run, and a yes is given for all its files at once.
    #[test]
    fn regression_fb20261231a_a_refused_file_is_asked_about_once_per_run() {
        let dir = dir("ask");
        std::fs::write(dir.join("a"), "a").unwrap();
        let req = Request {
            url: "http://ask.test/".into(),
            body: Body::File {
                path: dir.join("a").display().to_string(),
            },
            ..Default::default()
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        // Nobody to ask: said why, and how it could go.
        let e = rt.block_on(permit(&req)).unwrap_err();
        assert!(e.contains("ask.test") && e.contains("--files"), "{e}");
        let asked = Arc::new(Mutex::new(0));
        let count = asked.clone();
        let asker = Asker::new(move |ask| {
            *count.lock().unwrap() += 1;
            assert!(!ask.over());
            drop(ask);
        });
        rt.block_on(asker.scope(async {
            assert!(permit(&req).await.is_err());
            assert!(permit(&req).await.is_err());
        }));
        assert_eq!(*asked.lock().unwrap(), 1);
        rt.block_on(Asker::new(Ask::yes).scope(async {
            assert!(permit(&req).await.is_ok());
        }));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
