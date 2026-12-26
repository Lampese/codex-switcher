//! Manual, subscription-only probes. Only numeric samples reach the offline scorer.
use crate::api::usage::{build_chatgpt_headers, extract_chatgpt_auth, CHATGPT_CODEX_RESPONSES_API};
use crate::auth::{ensure_chatgpt_tokens_fresh, get_account};
use rand::seq::SliceRandom;
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use tauri::ipc::Channel;
use tokio::{
    process::Command,
    sync::{oneshot, Mutex},
    time::timeout,
};

static RUNNING: Mutex<Option<(String, oneshot::Sender<()>)>> = Mutex::const_new(None);
const VERSION: &str = "0.0.1797940709991";

fn detector() -> Result<PathBuf, &'static str> {
    let dir = dirs::home_dir()
        .ok_or("setup")?
        .join(".local/share/codex-switcher/dubias/node_modules/lmfpd");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(dir.join("package.json")).map_err(|_| "setup")?)
            .map_err(|_| "setup")?;
    if manifest["version"] != VERSION
        || ![
            "bin/fpd.js",
            "data/unified_bank.json",
            "data/shared_detector.bin",
        ]
        .iter()
        .all(|file| dir.join(file).is_file())
    {
        return Err("setup");
    }
    Ok(dir.join("bin/fpd.js"))
}

fn node() -> Command {
    let mut cmd = Command::new("node");
    cmd.kill_on_drop(true).env_clear();
    for key in ["PATH", "SystemRoot", "HOME", "USERPROFILE", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd
}

fn verdict(report: &Value) -> Result<Value, &'static str> {
    let a = &report["analysis"];
    let used = a["used_outputs"].as_u64().ok_or("report")?;
    let calibrated = used == 3 && a["probability_status"] == "reference_calibrated";
    let ranks: Vec<_> = a["results"]
        .as_array()
        .ok_or("report")?
        .iter()
        .take(3)
        .filter_map(|row| {
            let model = row["model"].as_str()?;
            if model.len() > 80
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b))
            {
                return None;
            }
            let probability = row["probability"]
                .as_f64()
                .filter(|v| calibrated && (0.0..=1.0).contains(v));
            Some(json!({"model":model,"probability":probability}))
        })
        .collect();
    if ranks.is_empty() || !(1..=3).contains(&used) || ranks[0]["model"] != a["prediction"] {
        return Err("report");
    }
    Ok(json!({"ranking":ranks,"used":used}))
}

// A fresh sequence of pulses prevents a fixed answer from passing every check.
fn audio_probe() -> (String, String) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let counts: [u8; 3] = std::array::from_fn(|_| rand::random_range(1..=4));
    let mut pcm = Vec::new();
    for count in counts {
        for _ in 0..count {
            for i in 0..2400 {
                let fade = (i.min(2400 - i) as f32 / 160.0).min(1.0);
                let tone = (std::f32::consts::TAU * 660.0 * i as f32 / 24000.0).sin();
                pcm.extend_from_slice(&((tone * fade * 14000.0) as i16).to_le_bytes());
            }
            pcm.resize(pcm.len() + 4800, 0);
        }
        pcm.resize(pcm.len() + 24000, 0);
    }
    let size = pcm.len() as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend((size + 36).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend([1, 0, 1, 0]);
    wav.extend(24000u32.to_le_bytes());
    wav.extend(48000u32.to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    wav.extend(pcm);
    (STANDARD.encode(wav), counts.map(|n| n.to_string()).join(""))
}

fn audio_result(text: &str, expected: &str) -> &'static str {
    if text.trim().eq_ignore_ascii_case("NONE") {
        return "missing";
    }
    let digits: String = text
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != ',')
        .collect();
    if digits == expected {
        "passed"
    } else if digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit()) {
        "mismatch"
    } else {
        "unreadable"
    }
}

struct Probe<'a> {
    client: reqwest::Client,
    headers: reqwest::header::HeaderMap,
    model: &'a str,
    metadata: Vec<Value>,
    valid: usize,
}
// Remember split numbers across SSE events and ignore repeated separators.
fn count_numbers(delta: &str, in_number: &mut bool) -> usize {
    let mut count = 0;
    for byte in delta.bytes() {
        let digit = byte.is_ascii_digit();
        if digit && !*in_number {
            count += 1;
        }
        *in_number = digit;
    }
    count
}

impl Probe<'_> {
    async fn send(
        &mut self,
        prompt: &str,
        audio: Option<String>,
        mut on_numbers: impl FnMut(usize) -> Result<(), &'static str>,
    ) -> Result<Value, &'static str> {
        let mut content = vec![json!({"type":"input_text","text":prompt})];
        if let Some(data) = audio {
            content.push(json!({"type":"input_audio","input_audio":{"data":data,"format":"wav"}}));
        }
        let mut response = self
            .client
            .post(CHATGPT_CODEX_RESPONSES_API)
            .headers(self.headers.clone())
            .json(&json!({
                "model":self.model,"store":false,"stream":true,"instructions":"You are Codex.",
                "input":[{"type":"message","role":"user","content":content}],
                "tools":[],"reasoning":{"effort":"low"}
            }))
            .send()
            .await
            .map_err(|_| "network")?;
        match response.status().as_u16() {
            200 => (),
            401 => return Err("auth"),
            429 => return Err("limit"),
            400 | 403 | 404 | 422 => return Err("unsupported"),
            _ => return Err("network"),
        }
        let buffered = response
            .headers()
            .get("x-codex-safety-buffering-enabled")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<bool>().ok());
        let mut pending = Vec::new();
        let mut received = 0;
        let mut in_number = false;
        let mut numbers = 0;
        while let Some(chunk) = response.chunk().await.map_err(|_| "network")? {
            received += chunk.len();
            if received > 4_194_304 {
                return Err("oversized");
            }
            pending.extend_from_slice(&chunk);
            let mut start = 0;
            while let Some(n) = pending[start..].iter().position(|b| *b == b'\n') {
                let line = &pending[start..start + n];
                start += n + 1;
                let Some(data) = line.strip_prefix(b"data:") else {
                    continue;
                };
                let Ok(event) = serde_json::from_slice::<Value>(data) else {
                    continue;
                };
                match event["type"].as_str() {
                    Some("response.output_text.delta") => {
                        numbers += count_numbers(
                            event["delta"].as_str().unwrap_or_default(),
                            &mut in_number,
                        );
                        on_numbers(numbers)?;
                    }
                    Some("response.failed" | "error") => return Err("rejected"),
                    Some("response.incomplete") => return Err("incomplete"),
                    Some("response.completed") => {
                        let r = &event["response"];
                        if r["status"] != "completed" {
                            return Err("incomplete");
                        }
                        self.metadata.push(json!({
                        "input":r["usage"]["input_tokens"].as_u64(),
                        "reasoning":r["usage"]["output_tokens_details"]["reasoning_tokens"].as_u64(),
                        "buffered":buffered,
                        "echo":r["model"].as_str().map(|m|m==self.model)
                    }));
                        return Ok(event);
                    }
                    _ => (),
                }
            }
            pending.drain(..start);
        }
        Err("incomplete")
    }
}

fn reply(event: &Value) -> Option<&str> {
    event["response"]["output"]
        .as_array()?
        .iter()
        .filter(|m| m["type"] == "message")
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find(|p| p["type"] == "output_text")?["text"]
        .as_str()
}

fn sample(text: &str, count: usize) -> Result<Value, &'static str> {
    if text.len() > 8192
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_whitespace() || b",[]".contains(&b))
    {
        return Err("format");
    }
    let numbers = text
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|s| s.parse::<u16>().ok().filter(|n| (1..=355).contains(n)))
        .count();
    if numbers * 100 < count * 55 {
        return Err("short");
    }
    Ok(json!({"text":text,"expected_count":count}))
}
#[tauri::command]
pub async fn stop_routing(check_id: String) {
    let mut active = RUNNING.lock().await;
    if active.as_ref().is_some_and(|(id, _)| id == &check_id) {
        if let Some((_, cancel)) = active.take() {
            let _ = cancel.send(());
        }
    }
}

#[tauri::command]
pub async fn check_routing(
    account_id: String,
    model: String,
    part: String,
    check_id: String,
    on_progress: Channel<Value>,
) -> Result<Value, &'static str> {
    cancellable(check_id, run_check(account_id, model, part, on_progress)).await
}

async fn cancellable(
    check_id: String,
    work: impl std::future::Future<Output = Result<Value, &'static str>>,
) -> Result<Value, &'static str> {
    let (sender, cancelled) = oneshot::channel();
    {
        let mut active = RUNNING.lock().await;
        if active
            .as_ref()
            .is_some_and(|(_, sender)| !sender.is_closed())
        {
            return Err("busy");
        }
        *active = Some((check_id, sender));
    }
    // Dropping work closes the HTTP stream or kills the local scorer (kill_on_drop).
    tokio::select! {
        biased;
        _ = cancelled => Err("cancelled"),
        result = work => result,
    }
}

// Compare input-token deltas only. Shared tokenizers cannot identify a GPT variant.
fn token_plan(bank: &Value) -> Result<Vec<(String, i64)>, &'static str> {
    let class = bank["classes"]
        .as_array()
        .and_then(|list| list.iter().find(|c| c["id"] == "o200k"))
        .ok_or("bank")?;
    let mut plan = Vec::new();
    for id in [
        "",
        "cjk-common",
        "arabic",
        "devanagari",
        "thai",
        "ja-news",
        "ko-news",
        "vi-prose",
        "emoji-faces",
        "code-yaml",
        "code-regex",
        "",
    ] {
        let (text, expected) = if id.is_empty() {
            ("", 0)
        } else {
            let (i, p) = bank["probes"]
                .as_array()
                .and_then(|list| list.iter().enumerate().find(|(_, p)| p["id"] == id))
                .ok_or("bank")?;
            (
                p["text"]
                    .as_str()
                    .filter(|s| s.len() <= 1024)
                    .ok_or("bank")?,
                class["counts"][i]
                    .as_i64()
                    .filter(|n| (0..=1024).contains(n))
                    .ok_or("bank")?,
            )
        };
        plan.push((format!("Reply with OK.\n<<<\n{text}\n>>>"), expected));
    }
    Ok(plan)
}
fn token_result(counts: &[i64], expected: &[i64]) -> Result<Value, &'static str> {
    if counts.len() != 12 || expected.len() != 12 {
        return Err("usage");
    }
    if counts[0] != counts[11] {
        return Err("drift");
    }
    let deltas: Vec<_> = counts[1..11].iter().map(|n| n - counts[0]).collect();
    let aligned = deltas
        .iter()
        .zip(&expected[1..11])
        .filter(|(got, want)| (**got - **want).abs() <= 1)
        .count();
    Ok(json!({"aligned":aligned,"deltas":deltas,"expected":&expected[1..11]}))
}

async fn run_check(
    account_id: String,
    model: String,
    part: String,
    channel: Channel<Value>,
) -> Result<Value, &'static str> {
    let progress = |percent: usize, stage: &str| {
        channel
            .send(json!({"percent":percent,"stage":stage}))
            .map_err(|_| "cancelled")
    };
    progress(0, "Preparing check")?;
    if !matches!(
        model.as_str(),
        "gpt-6.3-astra" | "gpt-6.2-sol" | "gpt-5.6-luna" | "gpt-6-luna"
    ) {
        return Err("unsupported");
    }
    let script = match part.as_str() {
        "audio" if model == "gpt-6.3-astra" => None,
        "fingerprint" | "repeat" | "sample" | "tokenizer" => Some(detector()?),
        _ => return Err("unsupported"),
    };
    if script.is_some() && part != "tokenizer" {
        let version = timeout(Duration::from_secs(5), node().arg("--version").output())
            .await
            .map_err(|_| "setup")?
            .map_err(|_| "setup")?;
        if !version.status.success()
            || String::from_utf8_lossy(&version.stdout)
                .trim_start_matches('v')
                .split('.')
                .next()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or_default()
                < 22
        {
            return Err("setup");
        }
    }
    progress(2, "Checking account access")?;
    let account = get_account(&account_id)
        .map_err(|_| "auth")?
        .ok_or("auth")?;
    extract_chatgpt_auth(&account).map_err(|_| "unsupported")?;
    let fresh = ensure_chatgpt_tokens_fresh(&account)
        .await
        .map_err(|_| "auth")?;
    let (token, id) = extract_chatgpt_auth(&fresh).map_err(|_| "auth")?;
    let mut probe = Probe {
        model: &model,
        headers: build_chatgpt_headers(token, id).map_err(|_| "auth")?,
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "network")?,
        metadata: vec![],
        valid: 0,
    };
    let result = run_part(&mut probe, &part, script, progress).await;
    let mut report = result.unwrap_or_else(|error| json!({"error":error}));
    if report["used"].is_null() && (part == "fingerprint" || part == "repeat" || part == "sample") {
        report["used"] = json!(probe.valid);
    }
    report["metadata"] = json!(probe.metadata);
    Ok(report)
}
async fn run_part(
    probe: &mut Probe<'_>,
    part: &str,
    script: Option<PathBuf>,
    progress: impl Fn(usize, &str) -> Result<(), &'static str>,
) -> Result<Value, &'static str> {
    if part == "audio" {
        progress(12, "Checking audio recognition")?;
        let (audio, expected) = audio_probe();
        let prompt = "Listen to the three groups of beeps separated by longer pauses. Return only the three beep counts in order, separated by commas. If you did not receive any audio, return NONE.";
        let event = probe.send(prompt, Some(audio), |_| Ok(())).await?;
        return Ok(json!({"audio":audio_result(reply(&event).ok_or("format")?,&expected)}));
    }
    let script = script.ok_or("setup")?;
    if part == "tokenizer" {
        let file = script
            .parent()
            .and_then(|p| p.parent())
            .ok_or("bank")?
            .join("data/tokenizer_bank.json");
        let bank: Value = serde_json::from_slice(&std::fs::read(file).map_err(|_| "bank")?)
            .map_err(|_| "bank")?;
        let mut counts = vec![];
        let mut expected = vec![];
        for (i, (prompt, n)) in token_plan(&bank)?.into_iter().enumerate() {
            progress(3 + i * 8, &format!("Checking tokenizer · {}/12", i + 1))?;
            let event = probe.send(&prompt, None, |_| Ok(())).await?;
            counts.push(
                event["response"]["usage"]["input_tokens"]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or("usage")?,
            );
            expected.push(n);
        }
        return token_result(&counts, &expected);
    }
    let file = tempfile::NamedTempFile::new().map_err(|_| "setup")?;
    let mut lengths: Vec<usize> = (292..=332).collect();
    lengths.shuffle(&mut rand::rng());
    let total = if part == "sample" { 1 } else { 3 };
    let mut samples = Vec::new();
    for (count, separator) in lengths
        .into_iter()
        .zip(["commas", "spaces", "commas and line breaks"])
        .take(total)
    {
        let step = samples.len() + 1;
        let stage = format!(
            "{} · {step}/{total}",
            if part == "repeat" {
                "Repeating fingerprint"
            } else {
                "Collecting fingerprint"
            }
        );
        progress(4 + samples.len() * 84 / total, &stage)?;
        let prompt=format!("Choose {count} integers from 1 to 355 inclusive. Make each choice independently by intuition. Repeats are allowed. Do not follow a pattern, sort, or use tools or code. Output only the numbers separated by {separator}, starting with your first choice.");
        let mut last = 0;
        let event = probe
            .send(&prompt, None, |n| {
                let value = 4 + (samples.len() * 84 + n.min(count) * 83 / count) / total;
                if value > last {
                    last = value;
                    progress(value, &stage)?
                }
                Ok(())
            })
            .await?;
        samples.push(sample(reply(&event).ok_or("format")?, count)?);
        probe.valid = samples.len();
    }
    progress(90, "Comparing fingerprints locally")?;
    score(script, file, &samples).await
}
async fn score(
    script: PathBuf,
    mut file: tempfile::NamedTempFile,
    samples: &[Value],
) -> Result<Value, &'static str> {
    serde_json::to_writer(file.as_file_mut(), samples).map_err(|_| "setup")?;
    let options = if samples.len() == 1 {
        vec!["--json"]
    } else {
        vec!["--strict", "--json"]
    };
    let output = timeout(
        Duration::from_secs(45),
        node()
            .arg(script)
            .arg("--input")
            .arg(file.path())
            .args(options)
            .output(),
    )
    .await
    .map_err(|_| "setup")?
    .map_err(|_| "setup")?;
    if !output.status.success() {
        return Err("scorer");
    }
    verdict(&serde_json::from_slice(&output.stdout).map_err(|_| "report")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_counts_split_numbers_once() {
        let mut inside = false;
        let mut delta = |text: &str| count_numbers(text, &mut inside);
        assert_eq!(delta("12, 3"), 2);
        assert_eq!(delta("45, \n 9"), 1);
        assert_eq!(delta("9"), 0);
        assert_eq!(count_numbers("", &mut inside), 0);
    }

    #[tokio::test]
    async fn stop_interrupts_pending_work_and_allows_restart() {
        let (ready, started) = oneshot::channel();
        let task = tokio::spawn(cancellable("first".into(), async {
            ready.send(()).unwrap();
            std::future::pending().await
        }));
        started.await.unwrap();
        stop_routing("old".into()).await;
        assert_eq!(
            cancellable("other".into(), async { Ok(Value::Null) }).await,
            Err("busy")
        );
        stop_routing("first".into()).await;
        assert_eq!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap(),
            Err("cancelled")
        );
        assert!(cancellable("next".into(), async { Ok(Value::Null) })
            .await
            .is_ok());
    }

    #[tokio::test]
    #[ignore = "requires local Dubias installation and archived JSON samples"]
    async fn offline_replay() {
        let path = std::env::var("DUBIAS_ARCHIVE").unwrap();
        let data: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let mut checked = 0;
        for account in data["accounts"].as_array().unwrap() {
            if account["dubias_valid_samples"] != 3 {
                continue;
            }
            let mut samples = Vec::new();
            for item in account["dubias_samples"].as_array().unwrap() {
                let event = json!({"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":item["text"]}]}]}});
                samples.push(
                    sample(
                        reply(&event).unwrap(),
                        item["expected_count"].as_u64().unwrap() as usize,
                    )
                    .unwrap(),
                );
            }
            let result = score(
                detector().unwrap(),
                tempfile::NamedTempFile::new().unwrap(),
                &samples,
            )
            .await;
            if checked == 0 {
                let quick = score(
                    detector().unwrap(),
                    tempfile::NamedTempFile::new().unwrap(),
                    &samples[..1],
                )
                .await
                .unwrap();
                assert_eq!(quick["used"], 1);
                assert!(quick["ranking"][0]["probability"].is_null());
                let bank = detector()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("data/tokenizer_bank.json");
                assert_eq!(
                    token_plan(&serde_json::from_slice(&std::fs::read(bank).unwrap()).unwrap())
                        .unwrap()
                        .len(),
                    12
                );
            }
            let r = result.unwrap();
            assert_eq!(r["ranking"][0]["model"], account["dubias_prediction"]);
            assert_eq!(r["ranking"].as_array().unwrap().len(), 3);
            checked += 1;
        }
        assert!(checked > 0);
    }

    #[test]
    fn rejects_malformed_samples() {
        assert!(sample("[1, 355, 1]", 3).is_ok());
        assert_eq!(sample("refused", 3), Err("format"));
        assert_eq!(sample("1,356", 2), Err("short"));
    }
    #[test]
    fn keeps_lower_confidence_without_inventing_partial_scores() {
        let mut report = json!({"analysis":{"prediction":"gpt-6.3-astra","probability_status":"reference_calibrated","used_outputs":3,"results":[{"model":"gpt-6.3-astra","probability":0.988}]}});
        assert_eq!(
            verdict(&report).unwrap()["ranking"][0]["probability"],
            0.988
        );
        report["analysis"]["used_outputs"] = json!(1);
        assert!(verdict(&report).unwrap()["ranking"][0]["probability"].is_null());
    }
    #[test]
    fn audio_requires_correct_counts() {
        let (wav, expected) = audio_probe();
        assert!(wav.starts_with("UklGR"));
        assert_eq!(audio_result(&expected, &expected), "passed");
        assert_eq!(audio_result("1, 2, 3", "123"), "passed");
        assert_eq!(audio_result("NONE", "123"), "missing");
        assert_eq!(audio_result("1,2,4", "123"), "mismatch");
        assert_eq!(audio_result("yes", "123"), "unreadable");
    }
    #[test]
    fn rejects_changing_token_overhead() {
        let mut counts = [10; 12];
        assert_eq!(token_result(&counts, &[0; 12]).unwrap()["aligned"], 10);
        counts[11] = 11;
        assert_eq!(token_result(&counts, &[0; 12]), Err("drift"));
    }
}
