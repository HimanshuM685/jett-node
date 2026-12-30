//! Runs the models the owner picked on the Jett site: downloads each one, checks it, hands it to
//! llama-server and tells the coordinator how it's going. Everything here can be repeated safely, so
//! a loop simply does it again when the picks change, and every half a minute.
use crate::proto::{ModelFile, ModelState, Report, State};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{process::Command, sync::watch, time::Instant};

const CHECK_EVERY: Duration = Duration::from_secs(30);
/// After something that trying again right away won't fix.
const TRY_AGAIN: Duration = Duration::from_secs(600);
/// Loading reads the whole file from disk.
const LOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// A download that sends nothing for this long is dead.
const STALLED: Duration = Duration::from_secs(60);
/// Disk to leave free.
const SPARE_DISK: u64 = 1 << 30;
/// A model that can't take calls of this many tokens isn't worth running.
const MIN_CONTEXT: u64 = 2048;
/// What the chat template adds to a call, which the coordinator doesn't count.
const TEMPLATE_TOKENS: u64 = 256;
/// Calls up to this long are taken without testing how fast the computer reads.
pub const SHORT_CONTEXT: u64 = 32_768;
/// How many tokens the test reads.
const TEST_TOKENS: usize = 4096;
/// The coordinator waits one second per this many tokens: `READ_PER_SEC` in its chat.rs.
const READ_PER_SEC: f64 = 50.0;
/// Every token read is compared with all before it. By this many, reading takes twice the time in all.
/// Measured with Spark-X2.5 on an Apple M5: 123,000 tokens took 270 seconds.
const SLOWS_AFTER: f64 = 50_000.0;
const NOT_RUNNING: &str =
    "The program that runs the models isn't answering. Run ./start.sh in the jett-node folder.";

pub struct Limits {
    /// Calls answered at the same time. Each needs its own memory.
    pub slots: u64,
    /// The longest call to take, whatever the memory. Processors read long prompts too slowly.
    pub context: u64,
    /// Bytes a model may use.
    pub memory: u64,
}

/// Something wrong, in words for the owner. `soon`: worth trying again in half a minute.
struct Problem {
    why: String,
    soon: bool,
}
type Fine = Result<(), Problem>;

fn soon(why: impl ToString) -> Problem {
    let why = why.to_string();
    Problem { why, soon: true }
}
fn later(why: impl ToString) -> Problem {
    let why = why.to_string();
    Problem { why, soon: false }
}

struct Entry {
    file: ModelFile,
    state: ModelState,
    /// The file is there and its checksum was right.
    have: bool,
    not_before: Instant,
}

pub struct Models {
    dir: PathBuf,
    local: String,
    http: reqwest::Client,
    downloads: reqwest::Client,
    limits: Limits,
    list: Vec<Entry>,
    say: watch::Sender<Report>,
}

/// Models come from Hugging Face and nowhere else, whatever the coordinator says.
fn from_hugging_face(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let known = host == "huggingface.co" || host.ends_with(".hf.co");
    url.scheme() == "https" && url.port().is_none() && known
}

/// Why this model can't be accepted. Its id becomes a file name and a line in a settings file.
fn refusal(m: &ModelFile) -> Option<&'static str> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let named = m.id.starts_with(|c: char| c.is_ascii_alphanumeric());
    let url = reqwest::Url::parse(&m.url);
    if !named || m.id.len() > 100 || !m.id.chars().all(plain) {
        Some("Refused: its name could be a path.")
    } else if !url.is_ok_and(|u| u.host_str() == Some("huggingface.co") && from_hugging_face(&u)) {
        Some("Refused: it isn't on huggingface.co.")
    } else if m.context == 0 || m.memory <= m.size {
        Some("Refused: its sizes make no sense.")
    } else {
        None
    }
}

/// The longest call this computer can take for a model. None: it doesn't have the memory.
fn context_for(m: &ModelFile, l: &Limits) -> Option<u64> {
    let wanted = m.context.min(l.context);
    let room = l.memory.checked_sub(m.size)?;
    // what it needs besides the file grows with the length of the call
    let fits = room as u128 * m.context as u128 / (m.memory - m.size) as u128 / l.slots as u128;
    let fits = fits.min(u64::MAX as u128) as u64;
    let context = if fits >= wanted {
        wanted
    } else {
        fits / 1024 * 1024
    };
    (context >= MIN_CONTEXT.min(m.context)).then_some(context)
}

/// The longest call that is read in time, by a computer that reads a short one at `speed` tokens per
/// second. Reading n tokens takes n / speed * (1 + n / SLOWS_AFTER), and may take n / READ_PER_SEC.
fn context_in_time(speed: f64) -> u64 {
    let n = SLOWS_AFTER * (speed / READ_PER_SEC - 1.0);
    (n as u64 / 1024 * 1024).max(SHORT_CONTEXT)
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

fn sha256(file: &Path) -> std::io::Result<String> {
    let mut f = fs::File::open(file)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        match f.read(&mut buf)? {
            0 => break,
            n => hash.update(&buf[..n]),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Hashing a gigabyte takes seconds, so it gets a thread of its own.
async fn matches(file: &Path, want: &str) -> bool {
    let file = file.to_path_buf();
    let got = tokio::task::spawn_blocking(move || sha256(&file)).await;
    got.is_ok_and(|r| r.is_ok_and(|got| got.eq_ignore_ascii_case(want)))
}

/// Free disk space where `dir` is, or None if `df` can't tell.
async fn free_disk(dir: &Path) -> Option<u64> {
    let out = Command::new("df").arg("-Pk").arg(dir).output().await.ok()?;
    let out = String::from_utf8(out.stdout).ok()?;
    let kb: u64 = out
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    Some(kb * 1024)
}

/// Download into `<file>.part`, going on where an earlier try stopped, and check it.
async fn download(
    http: &reqwest::Client,
    m: &ModelFile,
    file: &Path,
    mut percent: impl FnMut(u8),
) -> Fine {
    let part = file.with_extension("gguf.part");
    let disk = |e: std::io::Error| later(format!("Couldn't write the file: {e}"));
    let net = |e: reqwest::Error| soon(format!("The download stopped: {}", e.without_url()));
    let mut have = fs::metadata(&part).map_or(0, |f| f.len());
    if have > m.size {
        fs::remove_file(&part).map_err(disk)?;
        have = 0;
    }
    let need = (m.size - have).saturating_add(SPARE_DISK);
    if let Some(free) = free_disk(file.parent().unwrap_or(Path::new("."))).await {
        if free < need {
            let short = gb(need - free);
            return Err(later(format!("The disk is too full. Free up {short}.")));
        }
    }
    if have < m.size {
        let mut get = http.get(&m.url);
        if have > 0 {
            get = get.header("range", format!("bytes={have}-"));
        }
        let mut r = get.send().await.map_err(net)?;
        r = r.error_for_status().map_err(net)?;
        if r.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            have = 0; // the whole file again
        }
        // Plain writes, not tokio's: those can still be waiting when the connection breaks.
        let mut out = if have > 0 {
            fs::OpenOptions::new().append(true).open(&part)
        } else {
            fs::File::create(&part)
        }
        .map_err(disk)?;
        loop {
            let chunk = tokio::time::timeout(STALLED, r.chunk()).await;
            let chunk = chunk.map_err(|_| soon("The download stalled."))?;
            let Some(bytes) = chunk.map_err(net)? else {
                break;
            };
            have += bytes.len() as u64;
            if have > m.size {
                break; // the checksum will be wrong
            }
            out.write_all(&bytes).map_err(disk)?;
            percent((have * 100 / m.size) as u8);
        }
        if have < m.size {
            return Err(soon("The download stopped early."));
        }
    }
    if !matches(&part, &m.sha256).await {
        fs::remove_file(&part).map_err(disk)?;
        return Err(later("The download was damaged, so it was removed."));
    }
    fs::rename(&part, file).map_err(disk)
}

/// For talking to llama-server. It turns away calls for any host but localhost, which keeps websites
/// out, and from a container this computer goes by other names.
pub fn local_client() -> reqwest::Client {
    let host = reqwest::header::HeaderValue::from_static("localhost");
    let headers = [(reqwest::header::HOST, host)].into_iter().collect();
    let client = reqwest::Client::builder().default_headers(headers);
    client.build().unwrap()
}

impl Models {
    pub fn new(dir: PathBuf, local: String, limits: Limits, say: watch::Sender<Report>) -> Self {
        let redirects = reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() < 10 && from_hugging_face(a.url()) {
                a.follow()
            } else {
                a.error("sent somewhere else than Hugging Face")
            }
        });
        let downloads = reqwest::Client::builder().redirect(redirects);
        Models {
            dir,
            local,
            http: local_client(),
            downloads: downloads.connect_timeout(STALLED).build().unwrap(),
            limits,
            list: vec![],
            say,
        }
    }

    /// Never returns. `picked` is None until the coordinator has said what to run.
    pub async fn run(mut self, mut picked: watch::Receiver<Option<Vec<ModelFile>>>) {
        // llama-server waits for this file. One from last time stays: its models are still loaded.
        if !self.settings().exists() {
            if let Err(e) = self.write_settings("") {
                eprintln!("{}: {e}", self.settings().display());
            }
        }
        loop {
            let now = picked.borrow_and_update().clone();
            if let Some(now) = now {
                self.pick(now);
                // Picks that change meanwhile interrupt this. A download goes on where it stopped.
                tokio::select! {
                    _ = self.work() => {}
                    _ = picked.changed() => continue,
                }
            }
            let _ = tokio::time::timeout(CHECK_EVERY, picked.changed()).await;
        }
    }

    fn settings(&self) -> PathBuf {
        self.dir.join("models.ini")
    }
    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.gguf"))
    }

    fn write_settings(&self, sections: &str) -> std::io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        fs::write(self.settings(), format!("version = 1\n{sections}"))
    }

    fn pick(&mut self, files: Vec<ModelFile>) {
        let mut before = std::mem::take(&mut self.list);
        for file in files {
            if let Some(i) = before.iter().position(|e| e.file == file) {
                self.list.push(before.swap_remove(i));
                continue;
            }
            self.list.push(Entry {
                state: ModelState {
                    id: file.id.clone(),
                    state: State::Waiting,
                    percent: None,
                    context: None,
                    error: None,
                },
                file,
                have: false,
                not_before: Instant::now(),
            });
        }
    }

    fn tell(&self) {
        let report = self.list.iter().map(|e| e.state.clone()).collect();
        let new = Report { report };
        self.say.send_if_modified(|old| {
            let changed = *old != new;
            *old = new;
            changed
        });
    }

    fn set(&mut self, i: usize, state: State) {
        let s = &mut self.list[i].state;
        (s.state, s.percent, s.error) = (state, None, None);
        self.tell();
    }

    fn fail(&mut self, i: usize, p: Problem) {
        let e = &mut self.list[i];
        eprintln!("{}: {}", e.file.id, p.why);
        e.not_before = Instant::now() + if p.soon { Duration::ZERO } else { TRY_AGAIN };
        (e.state.state, e.state.percent) = (State::Failed, None);
        e.state.error = Some(p.why);
        self.tell();
    }

    /// Bring every picked model to where it can answer, or say why it can't.
    async fn work(&mut self) {
        let todo = |e: &Entry| e.state.state != State::Ready && e.not_before <= Instant::now();
        for i in 0..self.list.len() {
            if !todo(&self.list[i]) {
                continue;
            }
            if let Some(why) = refusal(&self.list[i].file) {
                self.fail(i, later(why));
                continue;
            }
            let m = self.list[i].file.clone();
            let context = context_for(&m, &self.limits);
            self.list[i].state.context = context;
            if context.is_none() {
                let need = gb(m.size + (m.memory - m.size) / 4 * self.limits.slots);
                let why = format!("Not enough memory: this computer can give it {}, and it needs about {need} even for short calls.", gb(self.limits.memory));
                self.fail(i, later(why));
                continue;
            }
            if !self.list[i].have && self.file(&m.id).exists() {
                self.set(i, State::Starting);
                self.list[i].have = matches(&self.file(&m.id), &m.sha256).await;
            }
            if !self.list[i].have {
                self.set(i, State::Waiting);
            }
        }
        self.tell();
        // Those that are here first, so they can earn while the rest download.
        self.serve().await;
        for i in 0..self.list.len() {
            let e = &self.list[i];
            if e.have || e.state.context.is_none() || !todo(e) {
                continue;
            }
            let (m, file) = (e.file.clone(), self.file(&e.file.id));
            println!("downloading {} ({})", m.id, gb(m.size));
            self.set(i, State::Downloading);
            let http = self.downloads.clone();
            let got = download(&http, &m, &file, |percent| {
                if self.list[i].state.percent != Some(percent) {
                    self.list[i].state.percent = Some(percent);
                    self.tell();
                }
            });
            match got.await {
                Ok(()) => {
                    self.list[i].have = true;
                    self.serve().await;
                }
                Err(p) => self.fail(i, p),
            }
        }
    }

    /// Give llama-server the models that are here, and load the ones that aren't ready yet.
    async fn serve(&mut self) {
        let mut sections = String::new();
        for e in self.list.iter().filter(|e| e.have) {
            let Some(context) = context_for(&e.file, &self.limits) else {
                continue;
            };
            let total = (context + TEMPLATE_TOKENS) * self.limits.slots;
            let file = self.file(&e.file.id);
            let id = &e.file.id;
            sections += &format!("\n[{id}]\nmodel = {}\nctx-size = {total}\n", file.display());
        }
        let known = fs::read_to_string(self.settings()).unwrap_or_default();
        let changed = known != format!("version = 1\n{sections}");
        if changed {
            if let Err(e) = self.write_settings(&sections) {
                eprintln!("{}: {e}", self.settings().display());
            }
        }
        let list = self.ask(if changed {
            "/models?reload=1"
        } else {
            "/models"
        });
        let up = list.await.is_ok();
        for i in 0..self.list.len() {
            let e = &self.list[i];
            if !e.have || e.state.context.is_none() {
                continue;
            }
            if !up {
                self.fail(i, soon(NOT_RUNNING));
            } else if e.state.state != State::Ready && e.not_before <= Instant::now() {
                self.set(i, State::Starting);
                match self.load(i).await {
                    Ok(()) => {
                        let mut context = self.list[i].state.context.unwrap_or(0);
                        if context > SHORT_CONTEXT {
                            let speed = self.speed(i).await.unwrap_or(0.0);
                            context = context.min(context_in_time(speed));
                            println!("it reads {speed:.0} tokens per second");
                        }
                        let e = &mut self.list[i];
                        e.state.context = Some(context);
                        println!("{} is ready, for calls up to {context} tokens", e.file.id);
                        self.set(i, State::Ready);
                    }
                    Err(p) => self.fail(i, p),
                }
            }
        }
    }

    async fn ask(&self, path: &str) -> Result<Value, reqwest::Error> {
        let get = self.http.get(format!("{}{path}", self.local));
        let r = get.timeout(Duration::from_secs(20)).send().await?;
        r.error_for_status()?.json().await
    }

    /// How many tokens per second a loaded model reads.
    async fn speed(&self, i: usize) -> Option<f64> {
        let call = json!({
            "model": self.list[i].file.id, "max_tokens": 1, "cache_prompt": false,
            "messages": [{ "role": "user", "content": "word ".repeat(TEST_TOKENS) }],
        });
        let post = self
            .http
            .post(format!("{}/v1/chat/completions", self.local));
        let post = post.timeout(Duration::from_secs(120)).json(&call);
        let answer: Value = post.send().await.ok()?.json().await.ok()?;
        answer["timings"]["prompt_per_second"].as_f64()
    }

    /// Load a model once, so that a computer that can't run it says so before it gets any calls.
    async fn load(&self, i: usize) -> Fine {
        let id = &self.list[i].file.id;
        let post = self.http.post(format!("{}/models/load", self.local));
        let post = post.json(&json!({ "model": id }));
        // An error here can mean that it's loaded already. The list below tells.
        let sent = post.timeout(Duration::from_secs(60)).send().await;
        sent.map_err(|_| soon(NOT_RUNNING))?;
        let start = Instant::now();
        while start.elapsed() < LOAD_TIMEOUT {
            let list = self.ask("/models").await.map_err(|_| soon(NOT_RUNNING))?;
            let all = list["data"].as_array();
            let m = all.and_then(|all| all.iter().find(|m| m["id"] == **id));
            let status = m.map(|m| &m["status"]);
            match status.and_then(|s| s["value"].as_str()) {
                Some("loaded" | "sleeping") => return Ok(()),
                Some("unloaded") if status.is_some_and(|s| s["failed"] == true) => {
                    return Err(later("It couldn't be loaded. That's usually too little free memory: close some programs, or pick fewer models."));
                }
                None => return Err(soon("The program that runs the models doesn't list it.")),
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
        Err(later("It took too long to load."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn model(id: &str, url: &str) -> ModelFile {
        ModelFile {
            id: id.into(),
            url: url.into(),
            sha256: "00".repeat(32),
            size: 1000,
            context: 500_000,
            memory: 6000,
        }
    }

    #[test]
    fn only_plain_names_and_hugging_face_are_accepted() {
        let good = "https://huggingface.co/a/b/resolve/c/d.gguf";
        assert_eq!(refusal(&model("spark-x2.5-1.7b", good)), None);
        for id in ["", "../a", "a/b", ".hidden", "a]\nmodel = x", "a b", "-a"] {
            assert!(refusal(&model(id, good)).is_some(), "{id:?}");
        }
        for url in [
            "http://huggingface.co/a",
            "https://huggingface.co:8443/a",
            "https://huggingface.co.evil.com/a",
            "https://evil.com/huggingface.co",
            "https://huggingface.co@evil.com/a",
            "https://cdn.hf.co/a",
            "file:///etc/passwd",
            "",
        ] {
            assert!(refusal(&model("a", url)).is_some(), "{url:?}");
        }
        let redirect = |u: &str| from_hugging_face(&reqwest::Url::parse(u).unwrap());
        assert!(redirect("https://us.aws.cdn.hf.co/x"));
        assert!(!redirect("https://evilhf.co/x") && !redirect("http://cdn.hf.co/x"));
        assert!(!redirect("https://169.254.169.254/x"));
    }

    #[test]
    fn context_follows_memory() {
        let m = model("a", ""); // 1000 for the file, 5000 more for 500,000 tokens
        let with = |memory, context, slots| {
            let l = Limits {
                slots,
                context,
                memory,
            };
            context_for(&m, &l)
        };
        assert_eq!(with(6000, u64::MAX, 1), Some(500_000));
        assert_eq!(with(6000, 32_768, 1), Some(32_768));
        assert_eq!(with(3500, u64::MAX, 1), Some(249_856)); // half, in whole 1024s
        assert_eq!(with(6000, u64::MAX, 2), Some(249_856));
        assert_eq!(with(1005, u64::MAX, 1), None);
        assert_eq!(with(900, u64::MAX, 1), None);
    }

    #[test]
    fn slow_computers_take_shorter_calls() {
        assert!(context_in_time(600.0) > 500_000);
        assert_eq!(context_in_time(150.0), 99_328);
        for slow in [0.0, 20.0, 60.0] {
            assert_eq!(context_in_time(slow), SHORT_CONTEXT);
        }
    }

    /// Serves `body` like Hugging Face does, but hangs up after `cut` bytes of an answer.
    async fn server(body: Vec<u8>, cut: usize) -> (String, &'static AtomicU64) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/m.gguf", l.local_addr().unwrap());
        let sent: &'static AtomicU64 = Box::leak(Default::default());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = vec![0; 4096];
                let n = s.read(&mut buf).await.unwrap();
                let head = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                let range = head.split("range: bytes=").nth(1);
                let from = range.map(|r| r.split('-').next().unwrap().parse::<usize>().unwrap());
                let rest = &body[from.unwrap_or(0)..];
                let status = from.map_or("200 OK", |_| "206 Partial Content");
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n",
                    rest.len()
                );
                s.write_all(head.as_bytes()).await.unwrap();
                let rest = &rest[..rest.len().min(cut)];
                s.write_all(rest).await.unwrap();
                sent.fetch_add(rest.len() as u64, SeqCst);
            }
        });
        (url, sent)
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jett-node-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn an_interrupted_download_goes_on_and_a_damaged_one_is_removed() {
        let dir = folder("download");
        let (file, part) = (dir.join("m.gguf"), dir.join("m.gguf.part"));
        let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let (url, sent) = server(body.clone(), 40_000).await;
        let mut m = model("m", &url);
        m.size = body.len() as u64;
        fs::write(&part, &body).unwrap();
        m.sha256 = sha256(&part).unwrap();
        fs::remove_file(&part).unwrap();

        let http = reqwest::Client::new();
        let mut seen = vec![];
        for left in [60_000, 20_000] {
            let e = download(&http, &m, &file, |p| seen.push(p)).await;
            assert!(e.err().unwrap().soon);
            assert_eq!(fs::metadata(&part).unwrap().len(), m.size - left);
        }
        assert!(download(&http, &m, &file, |p| seen.push(p)).await.is_ok());
        assert_eq!(fs::read(&file).unwrap(), body);
        assert!(!part.exists());
        assert_eq!(sent.load(SeqCst), m.size, "nothing was sent twice");
        assert!(seen.is_sorted() && seen.last() == Some(&100));

        // the wrong file: it's gone, and the good one stays
        m.sha256 = "00".repeat(32);
        fs::write(&part, vec![0; body.len()]).unwrap();
        let e = download(&http, &m, &file, |_| ()).await.err().unwrap();
        assert!(!e.soon && e.why.contains("damaged"));
        assert!(!part.exists() && file.exists());

        m.size = 1 << 60;
        let e = download(&http, &m, &file, |_| ()).await.err().unwrap();
        assert!(!e.soon && e.why.contains("disk is too full"), "{}", e.why);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn calls_to_the_model_server_say_localhost() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/models", l.local_addr().unwrap());
        tokio::spawn(async move { local_client().get(url).send().await });
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = vec![0; 4096];
        let n = s.read(&mut buf).await.unwrap();
        let head = String::from_utf8_lossy(&buf[..n]).to_lowercase();
        assert_eq!(head.matches("host:").count(), 1, "{head}");
        assert!(head.contains("host: localhost\r\n"), "{head}");
    }

    #[tokio::test]
    async fn downloads_dont_follow_a_redirect_elsewhere() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let _ = s.read(&mut [0; 4096]).await.unwrap();
            let to =
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\n\r\n";
            s.write_all(to.as_bytes()).await.unwrap();
        });
        let limits = Limits {
            slots: 1,
            context: 1,
            memory: 1,
        };
        let m = Models::new(
            PathBuf::new(),
            String::new(),
            limits,
            watch::channel(Report::default()).0,
        );
        let e = m.downloads.get(url).send().await.err().unwrap();
        assert!(e.is_redirect(), "{e:?}");
    }
}
