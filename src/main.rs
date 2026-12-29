//! Contributor node: dials out to the coordinator (works behind NAT), forwards jobs to a local
//! OpenAI-compatible server (llama.cpp `llama-server`), which may serve several models.
//! ponytail: non-streaming, and nothing proves which model answered.
mod proto;

use futures_util::{SinkExt, StreamExt};
use proto::{Hello, Job, JobResult, ToNode, MAX_RESULT_BYTES};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, Semaphore},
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
    /// Serve only these; every model the local server lists if empty.
    only: Vec<String>,
    capacity: usize,
}

#[tokio::main]
async fn main() {
    let cfg = config().unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(2);
    });
    let http = reqwest::Client::new(); // each job sets its own timeout, see `forward`
    loop {
        if let Err(e) = run(&cfg, &http).await {
            eprintln!("disconnected: {e}");
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

fn config() -> Result<Cfg, String> {
    let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let need = |k: &str, what: &str| get(k).ok_or(format!("set {k} ({what})"));
    let capacity = get("JETT_CAPACITY").unwrap_or("1".into()).parse().ok();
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
        only: get("JETT_MODELS")
            .map(|v| v.split(',').map(|m| m.trim().to_string()).collect())
            .unwrap_or_default(),
        capacity: capacity
            .filter(|c| (1..=64).contains(c))
            .ok_or("JETT_CAPACITY must be between 1 and 64")?,
    })
}

/// The models to offer: what the local server lists, narrowed by JETT_MODELS.
async fn local_models(cfg: &Cfg, http: &reqwest::Client) -> Result<Vec<String>, Box<dyn Error>> {
    let url = format!("{}/v1/models", cfg.local);
    let get = http.get(&url).timeout(Duration::from_secs(10)).send();
    let list: Value = get.await?.error_for_status()?.json().await?;
    let mut ids: Vec<String> = list["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(String::from))
        .collect();
    if let Some(m) = cfg.only.iter().find(|m| !ids.contains(m)) {
        return Err(format!("JETT_MODELS names {m}, but {url} does not list it").into());
    }
    if !cfg.only.is_empty() {
        ids = cfg.only.clone();
    }
    if ids.is_empty() {
        return Err(format!("{url} lists no models").into());
    }
    Ok(ids)
}

async fn run(cfg: &Cfg, http: &reqwest::Client) -> Result<(), Box<dyn Error>> {
    let models = local_models(cfg, http).await?;
    let mut req = cfg.coord.as_str().into_client_request()?;
    req.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {}", cfg.token))?,
    );
    // A refused token or a missing payout address comes back as an HTTP error with a reason.
    let (ws, _) = connect_async(req).await.map_err(|e| -> Box<dyn Error> {
        match e {
            tokio_tungstenite::tungstenite::Error::Http(r) => {
                let body = r.body().as_deref().unwrap_or_default();
                let why = String::from_utf8_lossy(body);
                format!("coordinator refused the node: HTTP {} {why}", r.status()).into()
            }
            e => e.into(),
        }
    })?;
    println!("connected to {}, offering {}", cfg.coord, models.join(", "));
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::text(serde_json::to_string(&Hello {
        models: models.clone(),
        capacity: cfg.capacity,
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
    let sem = Arc::new(Semaphore::new(cfg.capacity));
    let tasks: Arc<Mutex<HashMap<String, AbortHandle>>> = Default::default();

    let result = async {
        while let Some(m) = tokio::time::timeout(SILENCE, stream.next()).await.map_err(|_| "nothing heard for a minute")? {
            match m? {
                Message::Text(t) => {
                    let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
                    match serde_json::from_value::<ToNode>(v.clone()) {
                        Ok(ToNode::Job(mut job)) => {
                            if let Err(e) = restrict(&mut job.body, &models) {
                                let _ = out.send(encode(JobResult { id: job.id, ok: false, body: json!({"error": e}) }));
                                continue;
                            }
                            let (http, local, sem, out, tasks2) = (http.clone(), cfg.local.clone(), sem.clone(), out.clone(), tasks.clone());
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
                            if let Some(a) = tasks.lock().unwrap().remove(&id) { a.abort(); }
                        }
                        // unparseable job: answer instead of leaving the caller hanging
                        Err(e) => if let Some(id) = v["id"].as_str() {
                            let res = JobResult { id: id.into(), ok: false, body: json!({"error": format!("bad message: {e}")}) };
                            let _ = out.send(serde_json::to_string(&res).unwrap());
                        },
                    }
                }
                Message::Close(_) => {
                    eprintln!("coordinator closed the connection (does it sell any model this node serves?)");
                    break;
                }
                _ => {} // ping/pong/binary: ignore (tungstenite answers pings itself)
            }
        }
        Ok::<(), Box<dyn Error>>(())
    }.await;

    for a in tasks.lock().unwrap().values() {
        a.abort();
    }
    writer.abort();
    result
}

/// Refuse a model this node did not offer, and drop every field not in `ALLOWED_FIELDS`.
fn restrict(body: &mut Value, offered: &[String]) -> Result<(), &'static str> {
    let obj = body.as_object_mut().ok_or("body must be a JSON object")?;
    let model = obj.get("model").and_then(Value::as_str);
    if !model.is_some_and(|m| offered.iter().any(|o| o == m)) {
        return Err("this node does not offer that model");
    }
    obj.retain(|k, _| ALLOWED_FIELDS.contains(&k.as_str()));
    Ok(())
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
            json!({"model": "b"}),
            json!({"model": 1}),
            json!({}),
            json!([]),
        ] {
            assert!(restrict(&mut bad, &offered).is_err(), "{bad}");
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
