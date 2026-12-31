//! Contributor node: dials out to the coordinator (works behind NAT), runs the models its owner picked
//! on the Jett site (`models.rs`), and forwards jobs to them through llama.cpp's `llama-server`.
//! ponytail: non-streaming, and nothing proves which model answered.
mod models;
mod proto;

use futures_util::{SinkExt, StreamExt};
use models::{Limits, Models, SHORT_CONTEXT};
use proto::{Hello, Job, JobResult, ModelFile, Report, State, ToNode, MAX_RESULT_BYTES};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch, Semaphore},
    task::AbortHandle,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Message},
};

/// The only request fields passed to the model server, whatever the coordinator sends.
/// The coordinator's `FORWARDED_FIELDS` plus the two it sets itself: change both together, a field
/// missing here is dropped silently.
const ALLOWED_FIELDS: [&str; 16] = [
    "messages",
    "model",
    "temperature",
    "top_p",
    "top_k",
    "min_p",
    "stop",
    "seed",
    "presence_penalty",
    "frequency_penalty",
    "repeat_penalty",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "max_tokens",
    "stream",
];

/// The coordinator pings every 20 seconds. After this long without hearing anything the connection is
/// dead (the network changed, the computer slept), so give up on it and connect again.
const SILENCE: Duration = Duration::from_secs(60);

struct Cfg {
    coord: String,
    local: String,
    token: String,
    capacity: usize,
    /// Where the models are, for this program and for llama-server alike.
    dir: PathBuf,
    context: u64,
    memory: u64,
}

#[tokio::main]
async fn main() {
    let cfg = config().unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(2);
    });
    let http = models::local_client(); // each job sets its own timeout, see `forward`
    let limits = Limits {
        slots: cfg.capacity as u64,
        context: cfg.context,
        memory: cfg.memory,
    };
    let sem = Arc::new(Semaphore::new(cfg.capacity)); // one permit per call
                                                      // Downloads and models outlive a connection to the coordinator.
    let (pick, picked) = watch::channel(None);
    let (say, said) = watch::channel(Report::default());
    let models = Models::new(cfg.dir.clone(), cfg.local.clone(), limits, sem.clone(), say);
    tokio::spawn(models.run(picked));
    loop {
        if let Err(e) = run(&cfg, &http, &sem, &pick, &said).await {
            eprintln!("disconnected: {e}");
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// Three quarters of this computer's memory. start.sh says so itself (JETT_MEMORY_MB) when
/// the models run on a graphics chip.
fn usable_memory() -> u64 {
    let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let total = info.lines().find_map(|l| l.strip_prefix("MemTotal:"));
    let kb = total.and_then(|t| t.trim().trim_end_matches(" kB").parse::<u64>().ok());
    kb.unwrap_or(8 << 20) * 1024 / 4 * 3 // not Linux: a guess
}

fn config() -> Result<Cfg, String> {
    let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let need = |k: &str, what: &str| get(k).ok_or(format!("set {k} ({what})"));
    let number = |k: &str| match get(k) {
        Some(v) => v
            .parse()
            .map(Some)
            .map_err(|_| format!("{k} must be a number")),
        None => Ok(None),
    };
    Ok(Cfg {
        coord: need("JETT_COORDINATOR", "for example wss://host/node")?,
        local: need(
            "JETT_LOCAL",
            "base URL of the model server, for example http://127.0.0.1:8080",
        )?
        .trim_end_matches('/')
        .into(),
        token: need(
            "JETT_NODE_TOKEN",
            "create one on your Jett contributor page; earnings go to that account",
        )?,
        capacity: Some(number("JETT_CAPACITY")?.unwrap_or(1))
            .filter(|c| (1..=64).contains(c))
            .ok_or("JETT_CAPACITY must be between 1 and 64")? as usize,
        dir: get("JETT_MODELS_DIR").unwrap_or("models".into()).into(),
        context: number("JETT_CONTEXT")?.unwrap_or(SHORT_CONTEXT),
        memory: number("JETT_MEMORY_MB")?.map_or_else(usable_memory, |mb| mb << 20),
    })
}

async fn run(
    cfg: &Cfg,
    http: &reqwest::Client,
    sem: &Arc<Semaphore>,
    pick: &watch::Sender<Option<Vec<ModelFile>>>,
    said: &watch::Receiver<Report>,
) -> Result<(), Box<dyn Error>> {
    let mut req = cfg.coord.as_str().into_client_request()?;
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {}", cfg.token))?,
    );
    // A refused token or a missing payout address comes back as an HTTP error with a reason.
    let connecting = tokio::time::timeout(SILENCE, connect_async(req)).await;
    let connecting = connecting.map_err(|_| "no answer for a minute")?;
    let (ws, _) = connecting.map_err(|e| -> Box<dyn Error> {
        match e {
            tokio_tungstenite::tungstenite::Error::Http(r) => {
                let body = r.body().as_deref().unwrap_or_default();
                let why = String::from_utf8_lossy(body);
                format!("coordinator refused the node: HTTP {} {why}", r.status()).into()
            }
            e => e.into(),
        }
    })?;
    println!("connected to {}", cfg.coord);
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::text(serde_json::to_string(&Hello {
        models: vec![],
        capacity: cfg.capacity,
        reports: true,
    })?))
    .await?;

    let (out, mut outrx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(s) = outrx.recv().await {
            if sink.send(Message::text(s)).await.is_err() {
                break;
            }
        }
    });
    let (mut report, say) = (said.clone(), out.clone());
    report.mark_changed(); // the coordinator knows nothing yet
    let reporter = tokio::spawn(async move {
        while report.changed().await.is_ok() {
            let r = serde_json::to_string(&*report.borrow_and_update()).unwrap();
            if say.send(r).is_err() {
                break;
            }
        }
    });
    let tasks: Arc<Mutex<HashMap<String, AbortHandle>>> = Default::default();

    let result = async {
        while let Some(m) = tokio::time::timeout(SILENCE, stream.next())
            .await
            .map_err(|_| "nothing heard for a minute")?
        {
            match m? {
                Message::Text(t) => {
                    let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                        continue;
                    };
                    match serde_json::from_value::<ToNode>(v.clone()) {
                        Ok(ToNode::Job(mut job)) => {
                            if let Err(e) = restrict(&mut job.body, &ready(&said.borrow())) {
                                let _ = out.send(encode(JobResult {
                                    id: job.id,
                                    ok: false,
                                    body: json!({"error": e}),
                                }));
                                continue;
                            }
                            let (http, local, sem, out, tasks2) = (
                                http.clone(),
                                cfg.local.clone(),
                                sem.clone(),
                                out.clone(),
                                tasks.clone(),
                            );
                            let id = job.id.clone();
                            // Hold the lock across spawn+insert so the task can't remove its entry before it exists.
                            let mut t = tasks.lock().unwrap();
                            let h = tokio::spawn(async move {
                                let _permit = sem.acquire_owned().await;
                                let res = forward(&http, &local, job).await;
                                tasks2.lock().unwrap().remove(&res.id);
                                let _ = out.send(encode(res));
                            });
                            t.insert(id, h.abort_handle());
                        }
                        Ok(ToNode::Cancel { id }) => {
                            if let Some(a) = tasks.lock().unwrap().remove(&id) {
                                a.abort();
                            }
                        }
                        Ok(ToNode::Models { models }) => {
                            pick.send_if_modified(|now| {
                                let new = now.as_ref() != Some(&models);
                                *now = Some(models);
                                new
                            });
                        }
                        // unparseable job: answer instead of leaving the caller hanging
                        Err(e) => {
                            if let Some(id) = v["id"].as_str() {
                                let res = JobResult {
                                    id: id.into(),
                                    ok: false,
                                    body: json!({"error": format!("bad message: {e}")}),
                                };
                                let _ = out.send(serde_json::to_string(&res).unwrap());
                            }
                        }
                    }
                }
                Message::Close(_) => {
                    eprintln!("coordinator closed the connection");
                    break;
                }
                _ => {} // ping/pong/binary: ignore (tungstenite answers pings itself)
            }
        }
        Ok::<(), Box<dyn Error>>(())
    }
    .await;

    for a in tasks.lock().unwrap().values() {
        a.abort();
    }
    writer.abort();
    reporter.abort();
    result
}

fn ready(r: &Report) -> Vec<String> {
    let ready = r.report.iter().filter(|m| m.state == State::Ready);
    ready.map(|m| m.id.clone()).collect()
}

/// Refuse a model this node did not offer and anything but text, and drop every field not in
/// `ALLOWED_FIELDS`.
fn restrict(body: &mut Value, offered: &[String]) -> Result<(), &'static str> {
    let obj = body.as_object_mut().ok_or("body must be a JSON object")?;
    let model = obj.get("model").and_then(Value::as_str);
    if !model.is_some_and(|m| offered.iter().any(|o| o == m)) {
        return Err("this node does not offer that model");
    }
    let messages = obj.get("messages").and_then(Value::as_array);
    if !messages.is_some_and(|m| m.iter().all(text_only)) {
        return Err("messages must be an array, with only text in it");
    }
    obj.retain(|k, _| ALLOWED_FIELDS.contains(&k.as_str()));
    Ok(())
}

/// Whether a message carries only text. A model server may fetch the URL in an `image_url` part, which
/// would let callers reach this computer's network. The coordinator checks the same.
fn text_only(message: &Value) -> bool {
    match message.get("content") {
        None | Some(Value::Null | Value::String(_)) => true, // null: an assistant's tool calls
        Some(Value::Array(parts)) => parts.iter().all(|p| p["type"] == "text"),
        Some(_) => false,
    }
}

/// Serialize a result. An oversized one would make the coordinator drop this node, so fail it.
fn encode(res: JobResult) -> String {
    let s = serde_json::to_string(&res).unwrap();
    if s.len() <= MAX_RESULT_BYTES {
        return s;
    }
    let body = json!({"error": "result too large"});
    serde_json::to_string(&JobResult {
        id: res.id,
        ok: false,
        body,
    })
    .unwrap()
}

async fn forward(http: &reqwest::Client, local: &str, job: Job) -> JobResult {
    let id = job.id;
    let fail = |id: String, e: String| JobResult {
        id,
        ok: false,
        body: json!({"error": e}),
    };
    // Bounded: a hung local server fails the job instead of stalling the node forever. The
    // coordinator normally cancels first; this is the backstop.
    let timeout = Duration::from_secs(job.timeout_secs.unwrap_or(110));
    match http
        .post(format!("{local}/v1/chat/completions"))
        .timeout(timeout)
        .json(&job.body)
        .send()
        .await
    {
        Ok(r) => {
            let ok = r.status().is_success();
            match r.json::<Value>().await {
                Ok(body) => JobResult { id, ok, body },
                Err(e) => fail(id, format!("bad json from local server: {e}")),
            }
        }
        Err(e) => fail(id, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jobs_are_limited_to_offered_models_and_known_fields() {
        let offered = ["a".to_string()];
        let mut job = json!({"model": "a", "messages": [], "max_tokens": 5, "stream": false,
                             "grammar": "x", "id_slot": 0, "lora": []});
        assert!(restrict(&mut job, &offered).is_ok());
        let want = json!({"model": "a", "messages": [], "max_tokens": 5, "stream": false});
        assert_eq!(job, want);
        for mut bad in [
            json!({"model": "b", "messages": []}),
            json!({"model": 1, "messages": []}),
            json!({"messages": []}),
            json!({"model": "a"}),
            json!({"model": "a", "messages": "hi"}),
            json!([]),
        ] {
            assert!(restrict(&mut bad, &offered).is_err(), "{bad}");
        }
    }
    #[test]
    fn only_text_reaches_the_model_server() {
        let offered = ["a".to_string()];
        let try_content = |content: Value| {
            let first = json!({"role": "system", "content": "s"});
            let messages = json!([first, {"role": "user", "content": content}]);
            restrict(&mut json!({"model": "a", "messages": messages}), &offered).is_ok()
        };
        let text = json!({"type": "text", "text": "hi"});
        let image = json!({"type": "image_url", "image_url": {"url": "http://192.168.0.1/"}});
        for ok in [json!("hi"), json!(null), json!([text])] {
            assert!(try_content(ok.clone()), "{ok}");
        }
        let audio = json!([{"type": "input_audio"}]);
        for bad in [json!([text, image]), audio, json!(["hi"]), image.clone()] {
            assert!(!try_content(bad.clone()), "{bad}");
        }
    }
    #[test]
    fn oversized_result_becomes_a_small_failure() {
        let res = |n| JobResult {
            id: "j".into(),
            ok: true,
            body: json!("x".repeat(n)),
        };
        let back = |s: String| serde_json::from_str::<JobResult>(&s).unwrap();
        assert!(back(encode(res(10))).ok);
        let big = back(encode(res(MAX_RESULT_BYTES)));
        assert!(!big.ok && big.id == "j");
    }
}
