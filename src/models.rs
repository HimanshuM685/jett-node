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
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{watch, Semaphore},
    task::JoinSet,
    time::{interval_at, Instant, MissedTickBehavior},
};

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
/// The longest call to take on a processor.
pub const SHORT_CONTEXT: u64 = 32_768;
/// Calls up to this long are taken however slowly the computer reads: they are mostly answer.
const ANY_SPEED: u64 = 4096;
/// How many tokens the tests read: a short text and a longer one, to see how much reading slows down.
const TEST_TOKENS: [usize; 2] = [1024, 4096];
/// The coordinator waits one second per this many tokens: `READ_PER_SEC` in its chat.rs.
const READ_PER_SEC: f64 = 25.0;
/// Seconds it waits besides, for reading: half of its `JETT_JOB_TIMEOUT_SECS`. The answer needs the rest.
const READ_SECS: f64 = 60.0;
/// Every token read is compared with all before it. By this many, reading takes twice the time in all,
/// or sooner: it was 50,000 with Spark-X2.5 on an Apple M5's graphics chip, and 5,400 with Llama 3.2 1B on
/// its processor. So it's measured, and this is the most to believe.
const SLOWS_AFTER: f64 = 50_000.0;
const NOT_RUNNING: &str =
    "The program that runs the models isn't answering. Run ./start.sh in the jett-node folder.";
const NO_ROOM: &str = "Another model is answering a call. This one loads when there's room for it.";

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
    /// Calls were running while its speed was tested, so test again when there are none.
    retest: bool,
}

pub struct Models {
    dir: PathBuf,
    local: String,
    http: reqwest::Client,
    downloads: reqwest::Client,
    limits: Limits,
    /// Has a permit for every call that isn't running.
    calls: Arc<Semaphore>,
    list: Vec<Entry>,
    /// llama-server hasn't read the settings since they changed.
    reload: bool,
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
    let hex = |c: char| c.is_ascii_hexdigit();
    if !named || m.id.len() > 100 || !m.id.chars().all(plain) {
        Some("Refused: its name could be a path.")
    } else if !url.is_ok_and(|u| u.host_str() == Some("huggingface.co") && from_hugging_face(&u)) {
        Some("Refused: it isn't on huggingface.co.")
    } else if m.context == 0 || m.memory <= m.size {
        Some("Refused: its sizes make no sense.")
    } else if m.sha256.len() != 64 || !m.sha256.chars().all(hex) {
        Some("Refused: its checksum makes no sense.") // part of it becomes a file name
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

/// The longest call that is read in time, by a computer that took `short` and `long` to read two texts:
/// each is how many tokens, and seconds. Reading n tokens takes n * (each + more * n), and may take
/// READ_SECS + n / READ_PER_SEC. This is the n where the two are the same.
fn context_in_time(short: (f64, f64), long: (f64, f64)) -> u64 {
    let (fast, slow) = (short.1 / short.0, long.1 / long.0); // seconds per token
    let more = ((slow - fast) / (long.0 - short.0)).max(slow / (SLOWS_AFTER + long.0));
    let each = slow - more * long.0;
    let half = (1.0 / READ_PER_SEC - each) / (2.0 * more);
    let n = half + (half * half + READ_SECS / more).sqrt();
    (n as u64 / 1024 * 1024).max(ANY_SPEED)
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

/// Where a download is kept until it's complete. The name says which version of the model it is.
fn part_of(m: &ModelFile, file: &Path) -> PathBuf {
    file.with_extension(format!("{}.part", &m.sha256[..8]))
}

/// Remove what is left of downloads of other versions of this model.
fn remove_other_parts(m: &ModelFile, part: &Path) {
    let dir = fs::read_dir(part.parent().unwrap_or(Path::new(".")));
    for f in dir.into_iter().flatten().flatten() {
        let name = f.file_name();
        let version = name.to_str().and_then(|n| {
            let n = n.strip_prefix(&m.id)?.strip_prefix('.')?;
            n.strip_suffix(".part")
        });
        // "gguf": from before the name said it
        let old = version.is_some_and(|v| v == "gguf" || (v.len() == 8 && !v.contains('.')));
        if old && f.path() != part {
            let _ = fs::remove_file(f.path());
        }
    }
}

/// Download into a `.part` file, going on where an earlier try stopped, and check it.
async fn download(
    http: &reqwest::Client,
    m: &ModelFile,
    file: &Path,
    mut percent: impl FnMut(u8),
) -> Fine {
    let part = part_of(m, file);
    remove_other_parts(m, &part);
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
        let r = tokio::time::timeout(STALLED, get.send()).await;
        let mut r = r.map_err(|_| soon("The download stalled."))?.map_err(net)?;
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
/// out, and from a container this computer goes by other names. A proxy couldn't reach it.
pub fn local_client() -> reqwest::Client {
    let host = reqwest::header::HeaderValue::from_static("localhost");
    let headers = [(reqwest::header::HOST, host)].into_iter().collect();
    let client = reqwest::Client::builder().default_headers(headers);
    // llama-server closes a connection after 5 idle seconds, and a call sent just then would fail.
    let client = client.pool_max_idle_per_host(0);
    client.no_proxy().build().unwrap()
}

/// What llama-server's list says about a model. Null: it isn't there.
fn status<'a>(list: &'a Value, id: &str) -> &'a Value {
    let all = list["data"].as_array();
    let m = all.and_then(|all| all.iter().find(|m| m["id"] == *id));
    m.map_or(&Value::Null, |m| &m["status"])
}

impl Models {
    pub fn new(
        dir: PathBuf,
        local: String,
        limits: Limits,
        calls: Arc<Semaphore>,
        say: watch::Sender<Report>,
    ) -> Self {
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
            calls,
            list: vec![],
            reload: true, // an earlier run of this program may have changed them last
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
                retest: false,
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
            // By itself, so that the models that are here are looked after meanwhile.
            let (seen, mut percent) = watch::channel(0);
            let mut task = JoinSet::new(); // stops it when dropped
            task.spawn(async move {
                let seen = |p| {
                    seen.send_if_modified(|old| std::mem::replace(old, p) != p);
                };
                download(&http, &m, &file, seen).await
            });
            let mut check = interval_at(Instant::now() + CHECK_EVERY, CHECK_EVERY);
            check.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let got = loop {
                tokio::select! {
                    Some(got) = task.join_next() => break got.unwrap_or_else(|e| Err(soon(e))),
                    Ok(()) = percent.changed() => {
                        self.list[i].state.percent = Some(*percent.borrow_and_update());
                        self.tell();
                    }
                    _ = check.tick() => self.serve().await,
                }
            };
            match got {
                Ok(()) => {
                    self.list[i].have = true;
                    // It may still have an earlier version of the file loaded. If not, this fails.
                    let unload = format!("{}/models/unload?wait=1", self.local);
                    let id = json!({ "model": self.list[i].file.id });
                    let post = self.http.post(unload).json(&id);
                    let _ = post.timeout(Duration::from_secs(60)).send().await;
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
        self.reload |= changed;
        let list = self.ask(if self.reload {
            "/models?reload=1"
        } else {
            "/models"
        });
        let list = list.await;
        if list.is_ok() {
            self.reload = false;
        }
        for i in 0..self.list.len() {
            let e = &self.list[i];
            if !e.have || e.state.context.is_none() {
                continue;
            }
            let Ok(list) = &list else {
                self.fail(i, soon(NOT_RUNNING));
                continue;
            };
            let crashed = status(list, &e.file.id)["failed"] == true;
            if e.state.state == State::Ready && !crashed {
                if e.retest && !self.busy() {
                    self.measure(i).await;
                    self.tell();
                }
            } else if e.not_before <= Instant::now() {
                self.set(i, State::Starting);
                match self.load(i).await {
                    Ok(()) => {
                        self.measure(i).await;
                        self.set(i, State::Ready);
                    }
                    Err(p) => self.fail(i, p),
                }
            }
        }
    }

    /// Whether calls are running.
    fn busy(&self) -> bool {
        (self.calls.available_permits() as u64) < self.limits.slots
    }

    /// Work out the longest call to take for a loaded model.
    async fn measure(&mut self, i: usize) {
        let mut context = context_for(&self.list[i].file, &self.limits).unwrap_or(0);
        if context > ANY_SPEED {
            let busy = self.busy();
            let [short, long] = TEST_TOKENS;
            let short = self.read(i, short).await;
            let long = match short {
                Some(_) => self.read(i, long).await,
                None => None,
            };
            self.list[i].retest = busy || self.busy();
            let in_time = match (short, long) {
                (Some(short), Some(long)) => {
                    println!("it reads {:.0} tokens per second", long.0 / long.1);
                    // calls that run at the same time share its speed
                    let shared = |(n, secs)| (n, secs * self.limits.slots as f64);
                    context_in_time(shared(short), shared(long))
                }
                _ => ANY_SPEED, // too slow to finish the test
            };
            context = context.min(in_time);
        }
        let e = &mut self.list[i];
        e.state.context = Some(context);
        println!("{} is ready, for calls up to {context} tokens", e.file.id);
    }

    async fn ask(&self, path: &str) -> Result<Value, reqwest::Error> {
        let get = self.http.get(format!("{}{path}", self.local));
        let r = get.timeout(Duration::from_secs(20)).send().await?;
        r.error_for_status()?.json().await
    }

    /// Have a loaded model read about `n` tokens. Returns how many it was, and the seconds it took.
    async fn read(&self, i: usize, n: usize) -> Option<(f64, f64)> {
        let call = json!({
            "model": self.list[i].file.id, "max_tokens": 1, "cache_prompt": false,
            "messages": [{ "role": "user", "content": "word ".repeat(n) }],
        });
        let post = self
            .http
            .post(format!("{}/v1/chat/completions", self.local));
        let post = post.timeout(Duration::from_secs(240)).json(&call);
        let answer: Value = post.send().await.ok()?.json().await.ok()?;
        let t = &answer["timings"];
        Some((t["prompt_n"].as_f64()?, t["prompt_ms"].as_f64()? / 1000.0))
    }

    /// Load a model once, so that a computer that can't run it says so before it gets any calls.
    async fn load(&self, i: usize) -> Fine {
        let id = &self.list[i].file.id;
        let post = self.http.post(format!("{}/models/load", self.local));
        let post = post.json(&json!({ "model": id }));
        // An error here can mean that it's loaded already. The list below tells.
        let sent = post.timeout(Duration::from_secs(60)).send().await;
        let accepted = sent.map_err(|_| soon(NOT_RUNNING))?.status().is_success();
        let start = Instant::now();
        while start.elapsed() < LOAD_TIMEOUT {
            let list = self.ask("/models").await.map_err(|_| soon(NOT_RUNNING))?;
            let status = status(&list, id);
            match status["value"].as_str() {
                Some("loaded" | "sleeping") => return Ok(()),
                Some("unloaded") if !accepted => return Err(soon(NO_ROOM)),
                Some("unloaded") if status["failed"] == true => {
                    return Err(later("It couldn't be loaded. That's usually too little free memory: close some programs, or pick fewer models."));
                }
                // It was loaded, and a call for another model has taken its place since.
                Some("unloaded") => return Ok(()),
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
        for sha in ["", "../../ab", &"é".repeat(32), &"zz".repeat(32)] {
            let mut m = model("a", good);
            m.sha256 = sha.into();
            assert!(refusal(&m).is_some(), "{sha:?}");
        }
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
        // a computer that reads `speed` tokens per second at first, and half as many by `slows`
        let secs = |n: f64, speed: f64, slows: f64| n / speed * (1.0 + n / slows);
        let context = |speed, slows| {
            let [short, long] = TEST_TOKENS.map(|n| (n as f64, secs(n as f64, speed, slows)));
            context_in_time(short, long)
        };
        assert!(context(600.0, SLOWS_AFTER) > 500_000);
        assert_eq!(context(60.0, SLOWS_AFTER), 71_680);
        assert_eq!(context(33.0, SLOWS_AFTER), 20_480);
        assert_eq!(context(71.2, 5400.0), 11_264); // Llama 3.2 1B on a processor
        assert_eq!(context(18.0, SLOWS_AFTER), ANY_SPEED);
        for (speed, slows) in [(33.0, SLOWS_AFTER), (60.0, SLOWS_AFTER), (71.2, 5400.0)] {
            let n = context(speed, slows) as f64;
            let may = READ_SECS + n / READ_PER_SEC;
            assert!(secs(n, speed, slows) <= may, "{speed}");
        }
        // the short text took longer for each token, as on a graphics chip that has to wake up
        assert!(context_in_time((1024.0, 1.0), (4096.0, 2.0)) > 500_000);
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
        let file = dir.join("m.gguf");
        let body: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let (url, sent) = server(body.clone(), 40_000).await;
        let mut m = model("m", &url);
        m.size = body.len() as u64;
        fs::write(&file, &body).unwrap();
        m.sha256 = sha256(&file).unwrap();
        fs::remove_file(&file).unwrap();
        let part = part_of(&m, &file);
        // half of another version isn't continued but removed; another model's stays
        let other = [dir.join("m.gguf.part"), dir.join("m.12345678.part")];
        let stays = dir.join("m.1.12345678.part");
        for f in other.iter().chain([&stays]) {
            fs::write(f, "old").unwrap();
        }

        let http = reqwest::Client::new();
        let mut seen = vec![];
        for left in [60_000, 20_000] {
            let e = download(&http, &m, &file, |p| seen.push(p)).await;
            assert!(e.err().unwrap().soon);
            assert_eq!(fs::metadata(&part).unwrap().len(), m.size - left);
        }
        assert!(download(&http, &m, &file, |p| seen.push(p)).await.is_ok());
        assert_eq!(fs::read(&file).unwrap(), body);
        assert!(!part.exists() && stays.exists());
        assert!(!other.iter().any(|f| f.exists()));
        assert_eq!(sent.load(SeqCst), m.size, "nothing was sent twice");
        assert!(seen.is_sorted() && seen.last() == Some(&100));

        // the wrong file: it's gone, and the good one stays
        m.sha256 = "00".repeat(32);
        let part = part_of(&m, &file);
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
    async fn settings_are_read_again_until_it_works() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = format!("http://{}", l.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut asked = vec![];
            for answer in ["503 Busy", "200 OK", "200 OK"] {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                let n = s.read(&mut buf).await.unwrap();
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                asked.push(head.split(' ').nth(1).unwrap().to_string());
                let r = format!(
                    "HTTP/1.1 {answer}\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
                );
                s.write_all(r.as_bytes()).await.unwrap();
            }
            asked
        });
        let dir = std::env::temp_dir().join(format!("jett-reload-{}", std::process::id()));
        let limits = Limits {
            slots: 1,
            context: 1,
            memory: 1,
        };
        let calls = Arc::new(Semaphore::new(1));
        let say = watch::channel(Report::default()).0;
        let mut m = Models::new(dir.clone(), local, limits, calls, say);
        for _ in 0..3 {
            m.serve().await;
        }
        let _ = fs::remove_dir_all(&dir);
        let again = "/models?reload=1";
        assert_eq!(server.await.unwrap(), [again, again, "/models"]);
    }

    #[tokio::test]
    async fn every_call_to_the_model_server_gets_its_own_connection() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        // Answers once per connection, and leaves it open.
        tokio::spawn(async move {
            let mut open = vec![];
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let _ = s.read(&mut [0; 4096]).await.unwrap();
                let ok = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
                s.write_all(ok.as_bytes()).await.unwrap();
                open.push(s);
            }
        });
        let http = local_client();
        for _ in 0..2 {
            let get = http.get(&url).timeout(Duration::from_secs(2));
            assert_eq!(get.send().await.unwrap().text().await.unwrap(), "ok");
        }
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
            Arc::new(Semaphore::new(1)),
            watch::channel(Report::default()).0,
        );
        let e = m.downloads.get(url).send().await.err().unwrap();
        assert!(e.is_redirect(), "{e:?}");
    }
}
