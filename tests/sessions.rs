//! Offline end-to-end tests of the session flow — no Gemini, no network beyond
//! 127.0.0.1.
//!
//! The happy path drives `new --build` (which writes each card's meta into the
//! cache), seeds the remaining artifacts so every step is a cache hit, then
//! generates and inspects. The async ladder additionally points
//! `KAMISHIBAI_GEMINI_URL` at throwaway 127.0.0.1 listeners — one that never
//! answers, keeping a real detached worker alive deterministically, and one
//! answering HTTP 500, failing one card to prove a partial publish — so the
//! detached worker, status polling, cancel, interrupted, and partial contracts
//! are all exercised with real processes, real locks, and real HTTP.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use assert_cmd::Command;
use kamishibai::generation::artifact_cache::VISUAL_DIRECTORY;
use kamishibai::generation::visual_revision;
use kamishibai::session::{CardCell, LanguagePair, MAX_INTAKE_WORDS, MAX_PLAN_CARDS};
use tempfile::TempDir;

const CARDS_JSON: &str = r#"{
  "entries": [
    {
      "term": "canard",
      "meaning": "a duck",
      "pronunciation": "ka.naʁ",
      "transcription": "lə ka.naʁ",
      "importance": 5,
      "source": {
        "sentence": "The duck swam across the pond.",
        "lang": "en",
        "highlight": "duck",
        "hint": "a water bird",
        "context": "animals and nature"
      },
      "target": { "sentence": "Le canard a nagé dans l'étang.", "lang": "fr" }
    }
  ]
}"#;

const TWO_CARDS_JSON: &str = r#"{
  "entries": [
    {
      "term": "canard",
      "meaning": "a duck",
      "pronunciation": "ka.naʁ",
      "transcription": "lə ka.naʁ",
      "importance": 5,
      "source": {
        "sentence": "The duck swam across the pond.",
        "lang": "en",
        "highlight": "duck",
        "hint": "a water bird",
        "context": "animals and nature"
      },
      "target": { "sentence": "Le canard a nagé dans l'étang.", "lang": "fr" }
    },
    {
      "term": "lanterne",
      "meaning": "a lantern",
      "pronunciation": "lɑ̃.tɛʁn",
      "transcription": "la lɑ̃.tɛʁn",
      "importance": 4,
      "source": {
        "sentence": "The lantern lit the cellar.",
        "lang": "en",
        "highlight": "lantern",
        "hint": "a portable light",
        "context": "household objects"
      },
      "target": { "sentence": "La lanterne éclairait la cave.", "lang": "fr" }
    }
  ]
}"#;

const DUPLICATE_TERM_JSON: &str = r#"{
  "entries": [
    {
      "term": "bank",
      "meaning": "a financial institution",
      "pronunciation": "bæŋk",
      "transcription": "ðə bæŋk ɪz kloʊzd",
      "importance": 5,
      "source": {
        "sentence": "The bank is closed.",
        "lang": "en",
        "highlight": "bank",
        "hint": "where money is kept",
        "context": "financial services"
      },
      "target": { "sentence": "La banque est fermée.", "lang": "fr" }
    },
    {
      "term": "bank",
      "meaning": "the land beside a river",
      "pronunciation": "bæŋk",
      "transcription": "wi sɛt ɑn ðə bæŋk",
      "importance": 4,
      "source": {
        "sentence": "We sat on the river bank.",
        "lang": "en",
        "highlight": "bank",
        "hint": "land beside water",
        "context": "rivers and landscapes"
      },
      "target": { "sentence": "Nous nous sommes assis sur la rive.", "lang": "fr" }
    }
  ]
}"#;

fn cli(cache: &Path) -> Command {
    let mut command = Command::cargo_bin("kamishibai").expect("the binary must build");
    command
        .env("KAMISHIBAI_CACHE", cache)
        .env("GEMINI_API_KEY", "offline-dummy-key")
        .env("KAMISHIBAI_GEMINI_URL", "http://127.0.0.1:9");
    command
}

fn cli_at(cache: &Path, gemini: &str) -> Command {
    let mut command = cli(cache);
    command.env("KAMISHIBAI_GEMINI_URL", gemini);
    command
}

/// Run `new --build` with a fixed id, leaving the session understood.
fn understood_session(cache: &Path, out: &Path, id: &str, json: &str) {
    let cards = cache.join("cards.json");
    fs::write(&cards, json).expect("the cards JSON must write");
    cli(cache)
        .args([
            "new",
            "--build",
            cards.to_str().expect("cards path is utf8"),
            "--id",
            id,
            "--out",
            out.to_str().expect("out path is utf8"),
        ])
        .assert()
        .success();
}

fn card_dirs(cache: &Path) -> Vec<PathBuf> {
    let mut cells = Vec::new();
    let pairs = cache.join("cards");
    for pair in fs::read_dir(&pairs)
        .expect("cards directory must exist")
        .flatten()
    {
        for cell in fs::read_dir(pair.path())
            .expect("pair directory must exist")
            .flatten()
        {
            if cell.path().is_dir() {
                cells.push(cell.path());
            }
        }
    }
    cells
}

fn first_card_dir(cache: &Path) -> PathBuf {
    card_dirs(cache)
        .into_iter()
        .next()
        .expect("`new --build` created no card folder under the cache")
}

/// Find the cached cell of one card by the term inside its stored meta.
fn cell_of(cache: &Path, term: &str) -> PathBuf {
    for cell in card_dirs(cache) {
        if let Ok(text) = fs::read_to_string(cell.join("meta.json"))
            && text.contains(term)
        {
            return cell;
        }
    }
    panic!("no cached cell mentions '{term}'");
}

/// Add complete sentence labels to one imported card's cached metadata.
fn label_meta(cache: &Path, term: &str, register: &str, level: &str, kind: &str) {
    let path = cell_of(cache, term).join("meta.json");
    let mut record: serde_json::Value = serde_json::from_slice(
        fs::read(&path)
            .expect("the cached metadata must read")
            .as_slice(),
    )
    .expect("the cached metadata must decode");
    record["labels"] = serde_json::json!({
        "register": register,
        "level": level,
        "type": kind,
        "pinned": [],
        "approx": []
    });
    fs::write(
        path,
        serde_json::to_vec_pretty(&record).expect("the labeled metadata must encode"),
    )
    .expect("the labeled metadata must persist");
}

/// Build and publish one labeled imported session entirely from cached artifacts.
fn published_labeled_session(cache: &Path, out: &Path, id: &str, json: &str) {
    understood_session(cache, out, id, json);
    for cell in card_dirs(cache) {
        let text = fs::read_to_string(cell.join("meta.json")).expect("cached metadata must read");
        let term = if text.contains("lanterne") {
            "lanterne"
        } else {
            "canard"
        };
        label_meta(cache, term, "neutral", "b1", "statement");
        seed_artifacts(&cell);
    }
    cli(cache)
        .args(["generate", "--wait", id])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
}

/// Return one card item from a session JSON document by term.
fn card_named<'a>(document: &'a serde_json::Value, term: &str) -> &'a serde_json::Value {
    document["cards"]["items"]
        .as_array()
        .expect("the session document must carry cards")
        .iter()
        .find(|card| card["term"].as_str() == Some(term))
        .expect("the named card must be present")
}

fn fixture_jpeg() -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/hero/hero.jpg");
    assert!(path.is_file(), "missing JPEG fixture for the offline test");
    path
}

/// Seed everything but the meta (which `new --build` wrote) into one cell.
fn seed_artifacts(cell: &Path) {
    fs::write(cell.join("audio.wav"), b"RIFFxxxxWAVE").expect("seed voice");
    seed_visual_artifacts(cell);
}

/// Seed the current visual-policy artifacts into one card cell.
fn seed_visual_artifacts(cell: &Path) {
    let visual = cell.join(VISUAL_DIRECTORY).join(visual_revision());
    fs::create_dir_all(&visual).expect("seed visual directory");
    fs::write(
        visual.join("scene.json"),
        include_bytes!("fixtures/production-scene.json"),
    )
    .expect("seed scene");
    fs::copy(fixture_jpeg(), visual.join("picture.jpg")).expect("seed picture");
}

/// Read every generated artifact of one card for no-mutation assertions.
fn artifact_snapshot(cell: &Path) -> [Vec<u8>; 4] {
    let visual = cell.join(VISUAL_DIRECTORY).join(visual_revision());
    [
        fs::read(cell.join("meta.json")).expect("cached metadata must read"),
        fs::read(cell.join("audio.wav")).expect("cached audio must read"),
        fs::read(visual.join("scene.json")).expect("cached scene must read"),
        fs::read(visual.join("picture.jpg")).expect("cached picture must read"),
    ]
}

/// Poll `status --json` until its `phase` field satisfies the predicate,
/// panicking with the last seen phase when the deadline expires (a harness
/// failure, not a verdict).
fn poll_quiet_status(
    cache: &Path,
    id: &str,
    deadline: Duration,
    until: impl Fn(&str) -> bool,
) -> String {
    let started = Instant::now();
    loop {
        let output = cli(cache)
            .args(["status", id, "--json"])
            .output()
            .expect("status must run");
        let value: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null);
        let phase = value["phase"].as_str().unwrap_or("").to_string();
        if until(phase.as_str()) {
            return phase;
        }
        assert!(
            started.elapsed() < deadline,
            "status polling deadline expired; the phase never left '{phase}'"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Wait for a claimed, lock-backed worker, reporting the last status and worker
/// log if the process never becomes live within the startup deadline.
#[cfg(unix)]
fn poll_live_worker(cache: &Path, id: &str) {
    let deadline = Duration::from_secs(30);
    let started = Instant::now();
    loop {
        let output = cli(cache)
            .args(["status", id, "--json"])
            .timeout(deadline.saturating_sub(started.elapsed()))
            .output()
            .expect("status must run");
        let status: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null);
        if output.status.success()
            && status["phase"] == "generating"
            && status["worker"]["alive"] == true
            && status["worker"]["pid"].as_u64().is_some_and(|pid| pid > 0)
        {
            return;
        }
        assert!(
            started.elapsed() < deadline,
            "session '{id}' never reported a live worker within {deadline:?}; exit: {:?}\nstdout:\n{}\nstderr:\n{}\nworker.log:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            fs::read_to_string(cache.join("sessions").join(id).join("worker.log"))
                .unwrap_or_else(|error| format!("could not read worker log: {error}")),
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Start a 127.0.0.1 listener that accepts connections and never answers, so a
/// worker generating against it stays alive for the client timeout window.
fn stalled_gemini() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the stalled listener must bind");
    let port = listener
        .local_addr()
        .expect("the stalled listener has an address")
        .port();
    std::thread::spawn(move || {
        let mut parked = Vec::new();
        for stream in listener.incoming().flatten() {
            parked.push(stream);
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// Start one stalled endpoint that captures the worker's authenticated request.
fn observed_stalled_gemini() -> (String, Arc<Mutex<String>>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the observed listener must bind");
    let port = listener
        .local_addr()
        .expect("the observed listener has an address")
        .port();
    let request = Arc::new(Mutex::new(String::new()));
    let release = Arc::new(AtomicBool::new(false));
    let captured = request.clone();
    let permitted = release.clone();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the worker request must arrive");
        let mut scratch = [0u8; 65536];
        let count = stream.read(&mut scratch).expect("worker request must read");
        *captured.lock().expect("captured worker request must lock") =
            String::from_utf8_lossy(&scratch[..count]).into_owned();
        while !permitted.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    (format!("http://127.0.0.1:{port}"), request, release)
}

/// Start a 127.0.0.1 listener that answers every request with HTTP 500, so any
/// generation against it fails fast through its retries.
fn failing_gemini() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the failing listener must bind");
    let port = listener
        .local_addr()
        .expect("the failing listener has an address")
        .port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut scratch = [0u8; 65536];
            let _ = stream.read(&mut scratch);
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
            );
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// Start a metered stub that returns one valid bulk-correction response.
fn metered_bulk_correction_gemini() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the correction listener must bind");
    let port = listener
        .local_addr()
        .expect("the correction listener has an address")
        .port();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut scratch = [0u8; 65536];
            let _ = stream.read(&mut scratch);
            observed.fetch_add(1, Ordering::SeqCst);
            let body = bulk_correction_body();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (format!("http://127.0.0.1:{port}"), calls)
}

/// Start a correction stub that waits until the test commits the session plan.
fn blocked_bulk_correction_gemini() -> (String, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the correction listener must bind");
    let port = listener
        .local_addr()
        .expect("the correction listener has an address")
        .port();
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let observed = calls.clone();
    let permitted = release.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut scratch = [0u8; 65536];
            let _ = stream.read(&mut scratch);
            observed.fetch_add(1, Ordering::SeqCst);
            while !permitted.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let body = bulk_correction_body();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    (format!("http://127.0.0.1:{port}"), calls, release)
}

fn bulk_correction_body() -> String {
    serde_json::json!({
        "candidates": [{
            "content": {
                "parts": [{
                    "text": "{\"senses\":[{\"understanding\":\"a newspaper hoax\",\"tag\":\"dated\"}],\"message\":null}"
                }]
            }
        }]
    })
    .to_string()
}

/// Attach one nonzero authoritative cost to a committed session and return exact snapshots.
fn costed_session_snapshots(cache: &Path, id: &str) -> (PathBuf, Vec<u8>, PathBuf, Vec<u8>) {
    let directory = cache.join("sessions").join(id);
    let session_path = directory.join("session.json");
    let mut session: serde_json::Value = serde_json::from_slice(
        fs::read(&session_path)
            .expect("the committed session must exist")
            .as_slice(),
    )
    .expect("the committed session must decode");
    session["drafts"][0]["costs"] = serde_json::json!({"meta": {"nanos": 73_000}});
    let session_bytes = serde_json::to_vec_pretty(&session).expect("the session must encode");
    fs::write(&session_path, &session_bytes).expect("the costed session must write");
    let journal_path = fs::read_dir(&directory)
        .expect("the session directory must list")
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("costs-") && name.ends_with(".json"))
        })
        .expect("the committed session must have a cost journal");
    let mut journal: serde_json::Value = serde_json::from_slice(
        fs::read(&journal_path)
            .expect("the cost journal must exist")
            .as_slice(),
    )
    .expect("the cost journal must decode");
    journal["slots"][0] = serde_json::json!({"meta": {"nanos": 73_000}});
    let journal_bytes = serde_json::to_vec_pretty(&journal).expect("the journal must encode");
    fs::write(&journal_path, &journal_bytes).expect("the cost journal must write");
    (session_path, session_bytes, journal_path, journal_bytes)
}

#[derive(Debug, Default)]
struct GenerationCalls {
    meta: AtomicUsize,
    phonetics: AtomicUsize,
    explanation: AtomicUsize,
    sound: AtomicUsize,
    storyboard: AtomicUsize,
}

/// Read a complete local HTTP request before inspecting its JSON payload.
fn complete_request(stream: &mut std::net::TcpStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("request timeout must configure");
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0u8; 8192];
        let size = stream.read(&mut chunk).expect("request must read");
        if size == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..size]);
        let text = String::from_utf8_lossy(bytes.as_slice());
        let Some(header_end) = text.find("\r\n\r\n") else {
            continue;
        };
        let length = text[..header_end]
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length: ")
                    .or_else(|| line.strip_prefix("Content-Length: "))
            })
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        if bytes.len() >= header_end + 4 + length {
            break;
        }
    }
    String::from_utf8(bytes).expect("request must be UTF-8")
}

/// Start a metered stub whose delayed responses expose duplicate generators.
fn metered_generation_gemini(cell: PathBuf) -> (String, Arc<GenerationCalls>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the audio listener must bind");
    let port = listener
        .local_addr()
        .expect("the audio listener has an address")
        .port();
    let calls = Arc::new(GenerationCalls::default());
    let observed = calls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let counted = observed.clone();
            let cell = cell.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let request = complete_request(&mut stream);
                let sound = request.contains("gemini-3.8-flash-tts");
                let phonetics = request.contains("Verify only the two IPA fields");
                let explanation = request.contains("Your task is to write this explanation")
                    || request.contains("Your task is to check a finished explanation");
                let scene = request.contains("attentional_frame");
                let features = !scene && request.contains("coverage_audit");
                if sound {
                    counted.sound.fetch_add(1, Ordering::SeqCst);
                } else if phonetics {
                    counted.phonetics.fetch_add(1, Ordering::SeqCst);
                } else if explanation {
                    counted.explanation.fetch_add(1, Ordering::SeqCst);
                } else if scene || features {
                    counted.storyboard.fetch_add(1, Ordering::SeqCst);
                } else {
                    counted.meta.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(500));
                let content = if sound {
                    serde_json::json!({"inlineData": {"data": "AAA="}})
                } else if explanation {
                    let mut value = super::explanation::cat_response();
                    value["meanings"][0] = serde_json::json!({"head":"a duck","note":"a water bird beside the pond","from":"1"});
                    serde_json::json!({"text":value.to_string()})
                } else if scene {
                    serde_json::json!({"text": super::gemini::dynamic_scene().to_string()})
                } else if features {
                    serde_json::json!({"text": super::gemini::scene_features().to_string()})
                } else if phonetics {
                    serde_json::json!({"text": serde_json::json!({
                        "pronunciation": "kanaʁ",
                        "transcription": "lə kanaʁ a naʒe dɑ̃ letɑ̃"
                    }).to_string()})
                } else {
                    serde_json::json!({"text": serde_json::json!({
                        "pronunciation": "ka.naʁ",
                        "transcription": "lə ka.naʁ",
                        "meaning": "a duck",
                        "importance": 5,
                        "source_sentence": "The duck swam across the pond.",
                        "source_highlight": "duck",
                        "source_hint": "a water bird",
                        "source_context": "animals and nature",
                        "target_sentence": "Le canard a nagé dans l'étang.",
                        "labels": {
                            "register": "neutral",
                            "level": "b1",
                            "type": "statement",
                            "approx": []
                        }
                    }).to_string()})
                };
                let body = serde_json::json!({
                    "candidates": [{"content": {"parts": [content]}}],
                    "usageMetadata": {
                        "promptTokenCount": if phonetics { 7 } else { 10 },
                        "candidatesTokenCount": if phonetics { 3 } else { 5 },
                        "thoughtsTokenCount": if phonetics { 11 } else { 0 },
                        "totalTokenCount": if phonetics { 21 } else { 15 }
                    }
                })
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                if scene {
                    seed_visual_artifacts(cell.as_path());
                }
                let _ = stream.write_all(response.as_bytes());
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), calls)
}

/// Reap one child within a deadline and report only a successful exit.
fn finish_success(child: &mut std::process::Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().ok().flatten() {
            return status.success();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Wait for the detached worker to claim one session and record its pid.
#[cfg(unix)]
fn worker_pid(cache: &Path, id: &str) -> i64 {
    let path = cache.join("sessions").join(id).join("session.json");
    let started = Instant::now();
    loop {
        let text = fs::read_to_string(&path).expect("the session file must exist");
        let record: serde_json::Value =
            serde_json::from_str(text.as_str()).expect("the session file must be valid JSON");
        if let Some(pid) = record["worker"]["pid"].as_i64() {
            return pid;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the session must record a worker pid"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Seed a session whose detached worker provably stays alive: every artifact
/// except the voice is cached, so the worker blocks on one TTS request against
/// the stalled listener. Returns once `status` reports the worker alive.
#[cfg(unix)]
fn live_worker_session(cache: &Path, out: &Path, id: &str, gemini: &str) {
    understood_session(cache, out, id, CARDS_JSON);
    let cell = first_card_dir(cache);
    seed_visual_artifacts(&cell);
    cli_at(cache, gemini)
        .args(["generate", id])
        .assert()
        .success();
    poll_live_worker(cache, id);
}

#[test]
fn a_fully_cached_build_session_runs_to_published_offline() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "offline", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "offline"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let phase = poll_quiet_status(cache.path(), "offline", Duration::from_secs(5), |_| true);
    assert_eq!(
        phase, "published",
        "a fully-cached build session must run to published with no Gemini calls"
    );
}

#[test]
fn curation_cannot_replace_a_committed_costed_plan() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "costed-plan", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "costed-plan"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let (session_path, session_bytes, journal_path, journal_bytes) =
        costed_session_snapshots(cache.path(), "costed-plan");
    let (gemini, calls) = metered_bulk_correction_gemini();
    let commands = [
        vec!["select", "costed-plan", "--card", "canard", "--sense", "1"],
        vec!["exclude", "costed-plan", "--card", "canard"],
        vec![
            "correct",
            "costed-plan",
            "--card",
            "canard",
            "--note",
            "add its dated newspaper sense",
        ],
    ];
    let mut refused = Vec::new();
    let mut unchanged = Vec::new();
    for command in commands {
        fs::write(&session_path, &session_bytes).expect("the session snapshot must restore");
        fs::write(&journal_path, &journal_bytes).expect("the journal snapshot must restore");
        let output = cli_at(cache.path(), gemini.as_str())
            .args(command)
            .output()
            .expect("the curation command must run");
        refused.push(output.status.code() == Some(2));
        unchanged.push(
            fs::read(&session_path).ok().as_ref() == Some(&session_bytes)
                && fs::read(&journal_path).ok().as_ref() == Some(&journal_bytes),
        );
    }
    assert_eq!(
        (refused, unchanged, calls.load(Ordering::SeqCst)),
        (vec![true, true, true], vec![true, true, true], 0),
        "post-commit curation changed the stable plan or costs, or called Gemini"
    );
}

#[test]
fn a_bulk_correction_cannot_clear_a_plan_committed_while_gemini_answers() {
    use std::process::Stdio;
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "correction-race", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    let (gemini, calls, release) = blocked_bulk_correction_gemini();
    let mut correction = std::process::Command::new(env!("CARGO_BIN_EXE_kamishibai"))
        .args([
            "correct",
            "correction-race",
            "--card",
            "canard",
            "--note",
            "add its dated newspaper sense",
        ])
        .env("KAMISHIBAI_CACHE", cache.path())
        .env("KAMISHIBAI_GEMINI_URL", gemini.as_str())
        .env("GEMINI_API_KEY", "offline-dummy-key")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the correction command must spawn");
    let started = Instant::now();
    while calls.load(Ordering::SeqCst) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the correction provider call must arrive"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    cli(cache.path())
        .args(["generate", "--wait", "correction-race"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let session_path = cache
        .path()
        .join("sessions")
        .join("correction-race")
        .join("session.json");
    let committed = fs::read(&session_path).expect("the committed record must read");
    release.store(true, Ordering::SeqCst);
    let status = correction.wait().expect("the correction command must exit");
    assert_eq!(
        (
            status.code(),
            calls.load(Ordering::SeqCst),
            fs::read(session_path).ok(),
        ),
        (Some(2), 1, Some(committed)),
        "a correction response won its race against a newly committed plan"
    );
}

#[test]
fn concurrent_sessions_share_one_meta_and_sound_request_with_exact_costs() {
    let cache = TempDir::new().expect("cache tempdir");
    let first_out = TempDir::new().expect("first output tempdir");
    let second_out = TempDir::new().expect("second output tempdir");
    understood_session(cache.path(), first_out.path(), "audio-first", CARDS_JSON);
    understood_session(cache.path(), second_out.path(), "audio-second", CARDS_JSON);
    let cell = first_card_dir(cache.path());
    fs::remove_file(cell.join("meta.json")).expect("the shared meta must be absent");
    let (gemini, calls) = metered_generation_gemini(cell.clone());
    let spawn = |id: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_kamishibai"))
            .args(["generate", "--wait", id])
            .env("KAMISHIBAI_CACHE", cache.path())
            .env("KAMISHIBAI_GEMINI_URL", gemini.as_str())
            .env("GEMINI_API_KEY", "offline-dummy-key")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("the concurrent session must spawn")
    };
    let mut first = spawn("audio-first");
    let mut second = spawn("audio-second");
    let first_ok = finish_success(&mut first, Duration::from_secs(120));
    let second_ok = finish_success(&mut second, Duration::from_secs(120));
    let meta: serde_json::Value = serde_json::from_slice(
        fs::read(cell.join("meta.cost.json"))
            .expect("the meta cost must persist")
            .as_slice(),
    )
    .expect("the meta cost must decode");
    let sound: serde_json::Value = serde_json::from_slice(
        fs::read(cell.join("audio.cost.json"))
            .expect("the sound cost must persist")
            .as_slice(),
    )
    .expect("the sound cost must decode");
    let expected_sound = if time::OffsetDateTime::now_utc().year() < 2027 {
        50_000
    } else {
        100_000
    };
    assert_eq!(
        (
            first_ok,
            second_ok,
            calls.meta.load(Ordering::SeqCst),
            calls.phonetics.load(Ordering::SeqCst),
            calls.explanation.load(Ordering::SeqCst),
            calls.sound.load(Ordering::SeqCst),
            calls.storyboard.load(Ordering::SeqCst),
            meta["requests"].as_u64(),
            meta["cost"]["nanos"].as_u64(),
            sound["requests"].as_u64(),
            sound["cost"]["nanos"].as_u64(),
        ),
        (
            true,
            true,
            1,
            1,
            2,
            1,
            2,
            Some(4),
            Some(273_000),
            Some(1),
            Some(expected_sound),
        ),
        "two sessions sharing one card duplicated Gemini spend or corrupted its exact costs"
    );
}

#[test]
fn a_detached_generate_reaches_published_while_status_polls_it() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "detached", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "detached"])
        .assert()
        .success();
    let terminal = ["published", "partial", "failed", "interrupted", "cancelled"];
    let phase = poll_quiet_status(
        cache.path(),
        "detached",
        Duration::from_secs(120),
        |phase| terminal.contains(&phase),
    );
    assert_eq!(
        phase, "published",
        "a detached generate must reach published while status polls from outside"
    );
}

#[cfg(unix)]
#[test]
fn status_reports_a_live_worker_while_a_detached_run_is_in_flight() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let gemini = stalled_gemini();
    live_worker_session(cache.path(), out.path(), "live", gemini.as_str());
    let output = cli(cache.path())
        .args(["status", "live"])
        .timeout(Duration::from_secs(30))
        .output()
        .expect("status must run after the worker becomes live");
    let status = String::from_utf8(output.stdout).expect("status output must be UTF-8");
    cli(cache.path())
        .args(["cancel", "live"])
        .assert()
        .success();
    assert!(
        output.status.success()
            && status.contains("· generating")
            && status.contains("building 1 card (pid"),
        "status during a detached run must report the generating phase and a live worker; exit: {:?}\n{status}",
        output.status,
    );
}

#[cfg(unix)]
#[test]
fn detached_worker_inherits_the_environment_api_key() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let (gemini, request, release) = observed_stalled_gemini();
    live_worker_session(cache.path(), out.path(), "inherited", gemini.as_str());
    let started = Instant::now();
    let observed = loop {
        let observed = request
            .lock()
            .expect("captured worker request must lock")
            .clone();
        if !observed.is_empty() {
            break observed;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            break String::new();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let cancelled = cli(cache.path())
        .args(["cancel", "inherited"])
        .output()
        .expect("worker cancellation must run")
        .status
        .success();
    release.store(true, Ordering::SeqCst);
    assert_eq!(
        (
            cancelled,
            observed
                .to_ascii_lowercase()
                .contains("x-goog-api-key: offline-dummy-key"),
        ),
        (true, true),
        "the detached worker did not inherit and authenticate with its parent's environment key"
    );
}

#[cfg(unix)]
#[test]
fn cancelling_a_live_worker_marks_the_session_cancelled() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let gemini = stalled_gemini();
    live_worker_session(cache.path(), out.path(), "stop", gemini.as_str());
    cli(cache.path())
        .args(["cancel", "stop"])
        .assert()
        .success();
    let phase = poll_quiet_status(cache.path(), "stop", Duration::from_secs(10), |phase| {
        phase != "generating"
    });
    assert_eq!(
        phase, "cancelled",
        "cancelling a live worker must settle the session cancelled"
    );
}

#[cfg(unix)]
#[test]
fn a_later_generate_resumes_a_cancelled_session() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let gemini = stalled_gemini();
    live_worker_session(cache.path(), out.path(), "resume", gemini.as_str());
    cli(cache.path())
        .args(["cancel", "resume"])
        .assert()
        .success();
    poll_quiet_status(cache.path(), "resume", Duration::from_secs(10), |phase| {
        phase == "cancelled"
    });
    let value =
        json_stdout(cli_at(cache.path(), gemini.as_str()).args(["generate", "resume", "--json"]));
    let phase = value["phase"].as_str().map(String::from);
    cli(cache.path())
        .args(["cancel", "resume"])
        .assert()
        .success();
    assert_eq!(
        phase.as_deref(),
        Some("generating"),
        "a fresh generate command could not resume an earlier cancelled session"
    );
}

#[cfg(unix)]
#[test]
fn a_killed_worker_reads_interrupted_not_generating() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let gemini = stalled_gemini();
    live_worker_session(cache.path(), out.path(), "killed", gemini.as_str());
    let pid = worker_pid(cache.path(), "killed");
    std::process::Command::new("kill")
        .args(["-9", pid.to_string().as_str()])
        .status()
        .expect("kill must run");
    let phase = poll_quiet_status(cache.path(), "killed", Duration::from_secs(10), |phase| {
        phase != "generating"
    });
    assert_eq!(
        phase, "interrupted",
        "a SIGKILLed worker must read interrupted once the OS releases its lock"
    );
}

#[cfg(unix)]
#[test]
fn cancelling_an_interrupted_session_settles_it_cancelled() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let gemini = stalled_gemini();
    live_worker_session(cache.path(), out.path(), "settle", gemini.as_str());
    let pid = worker_pid(cache.path(), "settle");
    std::process::Command::new("kill")
        .args(["-9", pid.to_string().as_str()])
        .status()
        .expect("kill must run");
    poll_quiet_status(cache.path(), "settle", Duration::from_secs(10), |phase| {
        phase == "interrupted"
    });
    cli(cache.path())
        .args(["cancel", "settle"])
        .assert()
        .success();
    let phase = poll_quiet_status(cache.path(), "settle", Duration::from_secs(5), |_| true);
    assert_eq!(
        phase, "cancelled",
        "cancelling an interrupted session must settle it cancelled without signalling the stale pid"
    );
}

#[test]
fn a_run_with_one_unbuildable_card_publishes_partial() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "half", TWO_CARDS_JSON);
    seed_artifacts(&cell_of(cache.path(), "canard"));
    fs::remove_file(cell_of(cache.path(), "lanterne").join("meta.json"))
        .expect("the lanterne meta must be dropped");
    let gemini = failing_gemini();
    cli_at(cache.path(), gemini.as_str())
        .args(["generate", "--wait", "half"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let phase = poll_quiet_status(cache.path(), "half", Duration::from_secs(5), |_| true);
    assert_eq!(
        phase, "partial",
        "a run where one card cannot build must still publish the rest as partial"
    );
}

#[test]
fn failed_regeneration_cannot_redraw_a_completed_release_120_card() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "upgrade", TWO_CARDS_JSON);
    let complete = cell_of(cache.path(), "canard");
    let incomplete = cell_of(cache.path(), "lanterne");
    seed_artifacts(&complete);
    seed_visual_artifacts(&incomplete);
    cli_at(cache.path(), &failing_gemini())
        .args(["generate", "upgrade", "--wait"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let current = complete.join(VISUAL_DIRECTORY).join(visual_revision());
    let previous = complete
        .join(VISUAL_DIRECTORY)
        .join("7af429ca9fbf193469b715aca4707bdfdde09f6f68c1dcdeb332fd55503a3323");
    let picture = fs::read(current.join("picture.jpg")).expect("the published picture must read");
    fs::rename(&current, &previous).expect("the completed card must use the 1.20 visual revision");
    let before = json_stdout(cli(cache.path()).args(["status", "upgrade", "--json"]));
    let (gemini, calls) = metered_generation_gemini(incomplete);
    let retry = cli_at(cache.path(), &gemini)
        .args(["regenerate", "upgrade", "--failed", "--wait", "--json"])
        .timeout(Duration::from_secs(120))
        .output()
        .expect("the failed-card retry must run");
    let after = json_stdout(cli(cache.path()).args(["status", "upgrade", "--json"]));
    assert_eq!(
        (
            before["phase"].as_str(),
            card_named(&before, "canard")["artifacts"]["picture"].as_bool(),
            retry.status.success(),
            after["phase"].as_str(),
            card_named(&after, "lanterne")["artifacts"]["picture"].as_bool(),
            calls.meta.load(Ordering::SeqCst),
            calls.sound.load(Ordering::SeqCst),
            calls.storyboard.load(Ordering::SeqCst),
            current.join("scene.json").exists(),
            fs::read(previous.join("picture.jpg")).is_ok_and(|cached| cached == picture),
        ),
        (
            Some("partial"),
            Some(true),
            true,
            Some("published"),
            Some(true),
            0,
            1,
            0,
            false,
            true,
        ),
        "retrying the failed card spent requests on its completed 1.20 companion or lost its picture"
    );
}

#[test]
fn concurrent_edits_to_different_cards_both_survive() {
    use std::process::{Command as Process, Stdio};
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "race", TWO_CARDS_JSON);
    let binary = env!("CARGO_BIN_EXE_kamishibai");
    let racers: Vec<_> = [
        vec!["exclude", "race", "--card", "canard"],
        vec!["select", "race", "--card", "lanterne", "--sense", "1"],
    ]
    .into_iter()
    .map(|args| {
        Process::new(binary)
            .args(args)
            .env("KAMISHIBAI_CACHE", cache.path())
            .env("GEMINI_API_KEY", "offline-dummy-key")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a concurrent edit must spawn")
    })
    .collect();
    let all_succeeded = racers
        .into_iter()
        .all(|mut racer| racer.wait().expect("a racer must be reapable").success());
    let value = json_stdout(cli(cache.path()).args(["status", "race", "--json"]));
    let items = &value["candidates"]["items"];
    let canard_excluded = items[0]["included"].as_bool() == Some(false);
    let lanterne_selected = items[1]["senses"][0]["selected"].as_bool() == Some(true);
    assert!(
        all_succeeded && canard_excluded && lanterne_selected,
        "concurrent edits to different cards must both succeed and both land in the record"
    );
}

#[test]
fn concurrent_adjustments_to_different_cards_both_survive() {
    use std::process::{Command as Process, Stdio};
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "adjust-race", TWO_CARDS_JSON);
    let binary = env!("CARGO_BIN_EXE_kamishibai");
    let racers: Vec<_> = [
        vec!["adjust", "adjust-race", "--card", "canard", "--level", "b2"],
        vec![
            "adjust",
            "adjust-race",
            "--card",
            "lanterne",
            "--register",
            "formal",
        ],
    ]
    .into_iter()
    .map(|args| {
        Process::new(binary)
            .args(args)
            .env("KAMISHIBAI_CACHE", cache.path())
            .env("GEMINI_API_KEY", "offline-dummy-key")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("a concurrent adjustment must spawn")
    })
    .collect();
    let all_succeeded = racers.into_iter().all(|mut racer| {
        racer
            .wait()
            .expect("an adjuster must be reapable")
            .success()
    });
    let value = json_stdout(cli(cache.path()).args(["status", "adjust-race", "--json"]));
    assert_eq!(
        (
            all_succeeded,
            value["cards"]["pending"].as_u64(),
            card_named(&value, "canard")["adjustment"]["labels"]["level"].as_str(),
            card_named(&value, "lanterne")["adjustment"]["labels"]["register"].as_str(),
        ),
        (true, Some(2), Some("b2"), Some("formal")),
        "concurrent adjustments lost one card's serialized update"
    );
}

#[test]
fn cancelling_a_published_session_keeps_it_published() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "keep", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "keep"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    cli(cache.path())
        .args(["cancel", "keep"])
        .assert()
        .success();
    let phase = poll_quiet_status(cache.path(), "keep", Duration::from_secs(5), |_| true);
    assert_eq!(
        phase, "published",
        "cancelling an already-published session must leave it published, not cancelled"
    );
}

#[test]
fn result_before_publication_exits_with_the_not_ready_code() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "early", CARDS_JSON);
    cli(cache.path()).args(["result", "early"]).assert().code(4);
}

#[test]
fn result_deck_prints_one_existing_apkg_path() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "deck", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "deck"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let value = json_stdout(cli(cache.path()).args(["result", "deck", "--json"]));
    let path = value["paths"]["deck"]
        .as_str()
        .expect("result --json must carry the deck path")
        .to_string();
    assert!(
        path.ends_with(".apkg") && Path::new(path.as_str()).is_file(),
        "result --json must carry exactly one existing .apkg deck path"
    );
}

#[test]
fn a_corrupt_session_file_exits_with_the_operational_code() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "broken", CARDS_JSON);
    fs::write(
        cache
            .path()
            .join("sessions")
            .join("broken")
            .join("session.json"),
        "not json",
    )
    .expect("the session file must be overwritten");
    cli(cache.path())
        .args(["status", "broken"])
        .assert()
        .code(1);
}

#[test]
fn regenerate_before_generate_is_refused() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "fresh", CARDS_JSON);
    cli(cache.path())
        .args(["regenerate", "fresh", "--failed"])
        .assert()
        .code(2);
    let value = json_stdout(cli(cache.path()).args(["status", "fresh", "--json"]));
    assert_eq!(
        value["phase"].as_str(),
        Some("understood"),
        "regenerate before any generate must be refused, leaving the session understood"
    );
}

#[test]
fn generate_refuses_a_persisted_staged_rewrite_before_worker_or_provider_work() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "staged", CARDS_JSON);
    let session_path = cache.path().join("sessions/staged/session.json");
    let mut session: serde_json::Value = serde_json::from_slice(
        fs::read(&session_path)
            .expect("the staged session must read")
            .as_slice(),
    )
    .expect("the staged session must decode");
    session["drafts"] = serde_json::json!([{
        "term": "canard",
        "understanding": "a duck",
        "rewrite": {
            "previous": null,
            "selection": {
                "values": {
                    "register": "formal",
                    "level": null,
                    "kind": null
                },
                "pinned": ["register"],
                "approx": []
            },
            "note": "make it formal",
            "started": false
        }
    }]);
    let staged = serde_json::to_vec_pretty(&session).expect("the staged session must encode");
    fs::write(&session_path, &staged).expect("the staged session must persist");
    let (gemini, calls) = metered_bulk_correction_gemini();
    let output = cli_at(cache.path(), gemini.as_str())
        .args(["generate", "staged"])
        .output()
        .expect("the staged generate command must exit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let preserved = fs::read(&session_path).expect("the refused session must remain readable");
    let record: serde_json::Value =
        serde_json::from_slice(&preserved).expect("the refused session must remain valid");
    assert_eq!(
        (
            output.status.code(),
            stderr.contains("staged card changes waiting for regeneration"),
            stderr.contains("kamishibai regenerate staged --pending"),
            preserved == staged,
            calls.load(Ordering::SeqCst),
            record["phase"].as_str(),
            record["worker"].is_null(),
            record["drafts"][0]["rewrite"]["started"].as_bool(),
        ),
        (
            Some(2),
            true,
            true,
            true,
            0,
            Some("understood"),
            true,
            Some(false),
        ),
        "generate crossed the staged-rewrite preflight or mutated its pending session"
    );
}

#[test]
fn ordinary_regenerate_targets_refuse_staged_adjustments_without_mutation() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "guarded", CARDS_JSON);
    cli(cache.path())
        .args(["adjust", "guarded", "--card", "canard", "--level", "b2"])
        .assert()
        .success();
    let session = cache.path().join("sessions/guarded/session.json");
    let cell = cell_of(cache.path(), "canard");
    let before_session = fs::read(&session).expect("the staged session must read");
    let before_artifacts = artifact_snapshot(&cell);
    let reroll = cli(cache.path())
        .args(["regenerate", "guarded", "--card", "canard"])
        .output()
        .expect("the guarded reroll must exit");
    let retry = cli(cache.path())
        .args(["regenerate", "guarded", "--failed"])
        .output()
        .expect("the guarded retry must exit");
    assert_eq!(
        (
            reroll.status.code(),
            String::from_utf8_lossy(&reroll.stderr)
                .contains("kamishibai regenerate guarded --pending"),
            retry.status.code(),
            String::from_utf8_lossy(&retry.stderr)
                .contains("kamishibai regenerate guarded --pending"),
            fs::read(session).expect("the refused session must read"),
            artifact_snapshot(&cell),
        ),
        (
            Some(2),
            true,
            Some(2),
            true,
            before_session,
            before_artifacts,
        ),
        "an ordinary regenerate target crossed the staged-adjustment guard"
    );
}

#[test]
fn adjust_returns_current_labels_and_a_separate_pending_adjustment() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "tuned", CARDS_JSON);
    let published = json_stdout(cli(cache.path()).args(["status", "tuned", "--json"]));
    let value = json_stdout(cli(cache.path()).args([
        "adjust",
        "tuned",
        "--card",
        "canard",
        "--level",
        "b2",
        "--kind",
        "request",
        "--note",
        "keep it natural",
        "--json",
    ]));
    let card = card_named(&value, "canard");
    assert_eq!(
        (
            value["phase"].as_str(),
            value["result"].clone(),
            value["cards"]["pending"].as_u64(),
            card["artifacts"]["picture"].as_bool(),
            (
                card["labels"]["register"].as_str(),
                card["labels"]["level"].as_str(),
                card["labels"]["kind"].as_str(),
            ),
            (
                card["adjustment"]["state"].as_str(),
                card["adjustment"]["labels"]["register"].as_str(),
                card["adjustment"]["labels"]["level"].as_str(),
                card["adjustment"]["labels"]["kind"].as_str(),
                card["adjustment"]["labels"]["pinned"].as_array(),
                card["adjustment"]["note"].as_str(),
            ),
        ),
        (
            Some("published"),
            published["result"].clone(),
            Some(1),
            Some(true),
            (Some("neutral"), Some("b1"), Some("statement")),
            (
                Some("pending"),
                Some("neutral"),
                Some("b2"),
                Some("request"),
                serde_json::json!(["level", "kind"]).as_array(),
                Some("keep it natural"),
            ),
        ),
        "adjust must preserve the published card while exposing current and pending sentence labels separately"
    );
}

#[test]
fn successive_adjust_calls_patch_the_existing_pending_preset() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "patched", CARDS_JSON);
    cli(cache.path())
        .args([
            "adjust", "patched", "--card", "canard", "--level", "b2", "--note", "shorter",
        ])
        .assert()
        .success();
    let value = json_stdout(cli(cache.path()).args([
        "adjust",
        "patched",
        "--card",
        "canard",
        "--register",
        "formal",
        "--json",
    ]));
    let adjustment = &card_named(&value, "canard")["adjustment"];
    assert_eq!(
        (
            adjustment["labels"]["register"].as_str(),
            adjustment["labels"]["level"].as_str(),
            adjustment["labels"]["kind"].as_str(),
            adjustment["labels"]["pinned"].as_array(),
            adjustment["note"].as_str(),
        ),
        (
            Some("formal"),
            Some("b2"),
            Some("statement"),
            serde_json::json!(["register", "level"]).as_array(),
            Some("shorter"),
        ),
        "a later adjust call reset an omitted pending axis or note"
    );
}

#[test]
fn restoring_all_axes_and_clearing_the_note_removes_the_pending_adjustment() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "restored", CARDS_JSON);
    cli(cache.path())
        .args([
            "adjust", "restored", "--card", "canard", "--level", "b2", "--note", "shorter",
        ])
        .assert()
        .success();
    let value = json_stdout(cli(cache.path()).args([
        "adjust",
        "restored",
        "--card",
        "canard",
        "--restore",
        "all",
        "--note",
        "",
        "--json",
    ]));
    assert_eq!(
        (
            value["phase"].as_str(),
            value["cards"]["pending"].as_u64(),
            card_named(&value, "canard").get("adjustment"),
        ),
        (Some("published"), Some(0), None),
        "restoring the generated preset and clearing its note left a phantom pending rewrite"
    );
}

#[test]
fn adjust_requires_understanding_when_a_term_has_multiple_committed_senses() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(
        cache.path(),
        out.path(),
        "ambiguous-card",
        DUPLICATE_TERM_JSON,
    );
    for cell in card_dirs(cache.path()) {
        seed_artifacts(&cell);
    }
    cli(cache.path())
        .args(["generate", "--wait", "ambiguous-card"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let refused = cli(cache.path())
        .args([
            "adjust",
            "ambiguous-card",
            "--card",
            "bank",
            "--level",
            "b2",
        ])
        .output()
        .expect("ambiguous adjustment must exit");
    let accepted = cli(cache.path())
        .args([
            "adjust",
            "ambiguous-card",
            "--card",
            "bank",
            "--understanding",
            "the land beside a river",
            "--level",
            "b2",
        ])
        .output()
        .expect("disambiguated adjustment must exit");
    let value = json_stdout(cli(cache.path()).args(["status", "ambiguous-card", "--json"]));
    let cards = value["cards"]["items"]
        .as_array()
        .expect("the duplicate-term session must carry cards");
    let financial = cards
        .iter()
        .find(|card| card["understanding"].as_str() == Some("a financial institution"))
        .expect("the financial card must remain");
    let river = cards
        .iter()
        .find(|card| card["understanding"].as_str() == Some("the land beside a river"))
        .expect("the river card must remain");
    assert_eq!(
        (
            refused.status.code(),
            accepted.status.code(),
            financial.get("adjustment"),
            river["adjustment"]["labels"]["level"].as_str(),
        ),
        (Some(2), Some(0), None, Some("b2")),
        "adjust silently picked one sense or rejected an exact term-and-understanding identity"
    );
}

#[test]
fn regenerate_pending_activates_every_staged_card_in_one_batch() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "batch-tuned", TWO_CARDS_JSON);
    cli(cache.path())
        .args(["adjust", "batch-tuned", "--card", "canard", "--level", "b2"])
        .assert()
        .success();
    cli(cache.path())
        .args([
            "adjust",
            "batch-tuned",
            "--card",
            "lanterne",
            "--register",
            "formal",
        ])
        .assert()
        .success();
    let gemini = stalled_gemini();
    let value = json_stdout(cli_at(cache.path(), gemini.as_str()).args([
        "regenerate",
        "batch-tuned",
        "--pending",
        "--json",
    ]));
    let canard = card_named(&value, "canard");
    let lanterne = card_named(&value, "lanterne");
    let verdict = (
        value["phase"].as_str(),
        value["cards"]["pending"].as_u64(),
        canard["adjustment"]["state"].as_str(),
        lanterne["adjustment"]["state"].as_str(),
    );
    cli(cache.path())
        .args(["cancel", "batch-tuned"])
        .assert()
        .success();
    assert_eq!(
        verdict,
        (Some("generating"), Some(0), Some("active"), Some("active")),
        "regenerate --pending did not activate the entire staged batch before starting its worker"
    );
}

#[test]
fn regenerate_pending_keeps_an_untouched_card_ready() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "one-tuned", TWO_CARDS_JSON);
    cli(cache.path())
        .args(["adjust", "one-tuned", "--card", "canard", "--level", "b2"])
        .assert()
        .success();
    let untouched_cell = cell_of(cache.path(), "lanterne");
    let before = artifact_snapshot(&untouched_cell);
    let gemini = stalled_gemini();
    let value = json_stdout(cli_at(cache.path(), gemini.as_str()).args([
        "regenerate",
        "one-tuned",
        "--pending",
        "--json",
    ]));
    let untouched = card_named(&value, "lanterne");
    let verdict = (
        untouched["artifacts"]["meta"].as_bool(),
        untouched["artifacts"]["sound"].as_bool(),
        untouched["artifacts"]["scene"].as_bool(),
        untouched["artifacts"]["picture"].as_bool(),
        untouched.get("adjustment").is_none(),
        artifact_snapshot(&untouched_cell),
    );
    cli(cache.path())
        .args(["cancel", "one-tuned"])
        .assert()
        .success();
    assert_eq!(
        verdict,
        (Some(true), Some(true), Some(true), Some(true), true, before),
        "regenerate --pending invalidated or marked an untouched ready card"
    );
}

#[test]
fn regenerate_pending_without_adjustments_is_refused_without_mutation() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "no-pending", CARDS_JSON);
    let path = cache.path().join("sessions/no-pending/session.json");
    let before = fs::read(&path).expect("the session must read before refusal");
    let output = cli(cache.path())
        .args(["regenerate", "no-pending", "--pending"])
        .output()
        .expect("the pending regeneration must exit");
    let after = fs::read(path).expect("the session must read after refusal");
    assert_eq!(
        (output.status.code(), after),
        (Some(2), before),
        "regenerate --pending without staged adjustments mutated the session"
    );
}

#[test]
fn regenerate_pending_without_a_key_preserves_the_staged_session_and_cache() {
    let cache = TempDir::new().expect("cache tempdir");
    let data = TempDir::new().expect("data tempdir");
    let out = TempDir::new().expect("output tempdir");
    published_labeled_session(cache.path(), out.path(), "offline-pending", CARDS_JSON);
    cli(cache.path())
        .args([
            "adjust",
            "offline-pending",
            "--card",
            "canard",
            "--level",
            "b2",
        ])
        .assert()
        .success();
    let session = cache.path().join("sessions/offline-pending/session.json");
    let cell = cell_of(cache.path(), "canard");
    let before_session = fs::read(&session).expect("the staged session must read");
    let before_artifacts = artifact_snapshot(&cell);
    let mut command = Command::cargo_bin("kamishibai").expect("the binary must build");
    let output = command
        .env("KAMISHIBAI_CACHE", cache.path())
        .env("KAMISHIBAI_DATA", data.path())
        .env_remove("GEMINI_API_KEY")
        .args(["regenerate", "offline-pending", "--pending", "--json"])
        .output()
        .expect("the keyless pending command must exit");
    let error: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the key refusal must be JSON");
    assert_eq!(
        (
            output.status.code(),
            error["error"]["code"].as_str(),
            fs::read(session).expect("the refused session must read"),
            artifact_snapshot(&cell),
        ),
        (Some(2), Some("usage"), before_session, before_artifacts,),
        "a missing key activated or invalidated a staged pending batch"
    );
}

#[test]
fn excluding_every_card_leaves_nothing_to_generate() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "curate", CARDS_JSON);
    cli(cache.path())
        .args(["exclude", "curate", "--card", "canard"])
        .assert()
        .success();
    cli(cache.path())
        .args(["generate", "--wait", "curate"])
        .assert()
        .code(2);
    let value = json_stdout(cli(cache.path()).args(["status", "curate", "--json"]));
    assert_eq!(
        value["phase"].as_str(),
        Some("understood"),
        "excluding the only card must keep the session understood with nothing to generate"
    );
}

#[test]
fn invoking_new_with_no_words_exits_with_the_usage_code() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path()).args(["new"]).assert().code(2);
}

#[test]
fn selecting_a_sense_out_of_range_exits_with_the_usage_code() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "range", CARDS_JSON);
    cli(cache.path())
        .args(["select", "range", "--card", "canard", "--sense", "2"])
        .assert()
        .code(2);
}

#[test]
fn acting_on_a_missing_session_exits_with_the_not_found_code() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path()).args(["status", "ghost"]).assert().code(3);
}

#[test]
fn mixing_build_with_word_is_refused_at_parse() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path())
        .args(["new", "--build", "cards.json", "--word", "bank"])
        .assert()
        .code(2);
}

#[test]
fn requesting_two_result_selectors_is_refused_at_parse() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path())
        .args(["result", "x", "--deck", "--pdf"])
        .assert()
        .code(2);
}

#[test]
fn a_regenerate_note_without_a_card_is_refused_at_parse() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path())
        .args(["regenerate", "x", "--failed", "--note", "rewrite it"])
        .assert()
        .code(2);
}

#[test]
fn regenerate_json_and_quiet_conflict_is_refused() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path())
        .args(["regenerate", "x", "--failed", "--json", "-q"])
        .assert()
        .code(2);
}

#[test]
fn regenerate_rebuilds_instead_of_resting_at_understood() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "rebuild", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "rebuild"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let gemini = failing_gemini();
    cli_at(cache.path(), &gemini)
        .args(["regenerate", "rebuild", "--card", "canard", "--wait"])
        .timeout(Duration::from_secs(120))
        .output()
        .expect("regenerate must run to completion");
    let phase = poll_quiet_status(cache.path(), "rebuild", Duration::from_secs(5), |p| {
        p != "understood"
    });
    assert_ne!(
        phase, "understood",
        "regenerate must run a worker to rebuild, never drop the session back to understood"
    );
}

/// Run one command expecting `--json` mode, parsing stdout as the single document.
fn json_stdout(command: &mut Command) -> serde_json::Value {
    let output = command.output().expect("the command must run");
    serde_json::from_slice(&output.stdout).expect("stdout must carry one JSON document")
}

/// Run `new --build --json` with a fixed id, returning the creation document.
fn understood_session_json(cache: &Path, out: &Path, id: &str, json: &str) -> serde_json::Value {
    let cards = cache.join("cards.json");
    fs::write(&cards, json).expect("the cards JSON must write");
    json_stdout(cli(cache).args([
        "new",
        "--build",
        cards.to_str().expect("cards path is utf8"),
        "--id",
        id,
        "--out",
        out.to_str().expect("out path is utf8"),
        "--json",
    ]))
}

#[test]
fn a_build_session_returns_its_document_in_json_mode() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let value = understood_session_json(cache.path(), out.path(), "jdoc", CARDS_JSON);
    assert_eq!(
        (
            value["ok"].as_bool(),
            value["session"].as_str(),
            value["phase"].as_str(),
            value["candidates"]["items"][0]["term"].as_str(),
        ),
        (Some(true), Some("jdoc"), Some("understood"), Some("canard")),
        "new --json must print the created session's document instead of the preview"
    );
}

#[test]
fn a_build_session_imports_without_any_api_key() {
    let cache = TempDir::new().expect("cache tempdir");
    let data = TempDir::new().expect("data tempdir");
    let out = TempDir::new().expect("output tempdir");
    let cards = cache.path().join("offline-cards.json");
    fs::write(&cards, CARDS_JSON).expect("cards JSON must write");
    let mut command = Command::cargo_bin("kamishibai").expect("the binary must build");
    let output = command
        .env("KAMISHIBAI_CACHE", cache.path())
        .env("KAMISHIBAI_DATA", data.path())
        .env_remove("GEMINI_API_KEY")
        .env_remove("KAMISHIBAI_GEMINI_URL")
        .args([
            "new",
            "--build",
            cards.to_str().expect("cards path is utf8"),
            "--id",
            "offline-no-key",
            "--out",
            out.path().to_str().expect("output path is utf8"),
            "--json",
        ])
        .output()
        .expect("offline build import must run");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("build stdout must be JSON");
    assert_eq!(
        (
            output.status.code(),
            value["session"].as_str(),
            value["phase"].as_str(),
        ),
        (Some(0), Some("offline-no-key"), Some("understood")),
        "new --build unexpectedly required a Gemini key"
    );
}

#[test]
fn a_relative_output_is_absolute_in_the_creation_document() {
    let cache = TempDir::new().expect("cache tempdir");
    let work = TempDir::new().expect("work tempdir");
    let cards = work.path().join("cards.json");
    fs::write(&cards, CARDS_JSON).expect("cards JSON must write");
    let value = json_stdout(cli(cache.path()).current_dir(work.path()).args([
        "new",
        "--build",
        cards.to_str().expect("cards path is utf8"),
        "--id",
        "absolute-json-out",
        "--out",
        "exports",
        "--json",
    ]));
    let output = Path::new(
        value["out"]
            .as_str()
            .expect("creation output must be a string"),
    );
    assert!(
        output.is_absolute() && output.ends_with("exports"),
        "new --json returned a non-absolute output path: {}",
        output.display()
    );
}

#[test]
fn a_relative_environment_output_stays_absolute_in_status_and_result_json() {
    let cache = TempDir::new().expect("cache tempdir");
    let work = TempDir::new().expect("work tempdir");
    let cards = work.path().join("cards.json");
    fs::write(&cards, CARDS_JSON).expect("cards JSON must write");
    cli(cache.path())
        .current_dir(work.path())
        .env("KAMISHIBAI_OUTPUT", "exports")
        .args([
            "new",
            "--build",
            cards.to_str().expect("cards path is utf8"),
            "--id",
            "absolute-json-paths",
        ])
        .assert()
        .success();
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .current_dir(work.path())
        .args(["generate", "--wait", "absolute-json-paths"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let status = json_stdout(cli(cache.path()).current_dir(work.path()).args([
        "status",
        "absolute-json-paths",
        "--json",
    ]));
    let result = json_stdout(cli(cache.path()).current_dir(work.path()).args([
        "result",
        "absolute-json-paths",
        "--json",
    ]));
    let paths = [
        status["out"].as_str().expect("status out must be a string"),
        result["paths"]["deck"]
            .as_str()
            .expect("result deck must be a string"),
        result["paths"]["pdf"]
            .as_str()
            .expect("result pdf must be a string"),
        result["paths"]["dir"]
            .as_str()
            .expect("result dir must be a string"),
    ];
    assert!(
        paths.iter().all(|path| Path::new(path).is_absolute())
            && Path::new(paths[3]).ends_with("exports")
            && paths[0] == paths[3]
            && Path::new(paths[1]).parent() == Some(Path::new(paths[3]))
            && Path::new(paths[2]).parent() == Some(Path::new(paths[3])),
        "status/result JSON returned a non-absolute output path: {paths:?}"
    );
}

#[test]
fn excluding_a_card_in_json_mode_returns_the_post_mutation_document() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jmut", CARDS_JSON);
    let value =
        json_stdout(cli(cache.path()).args(["exclude", "jmut", "--card", "canard", "--json"]));
    assert_eq!(
        (
            value["candidates"]["items"][0]["included"].as_bool(),
            value["candidates"]["items"][0]["senses"][0]["selected"].as_bool(),
        ),
        (Some(false), Some(false)),
        "exclude --json must return the document with the card excluded and its sense deselected"
    );
}

#[test]
fn a_detached_generate_in_json_mode_reports_the_generating_phase() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jbg", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    let value = json_stdout(cli(cache.path()).args(["generate", "jbg", "--json"]));
    let terminal = ["published", "partial", "failed", "interrupted", "cancelled"];
    poll_quiet_status(cache.path(), "jbg", Duration::from_secs(120), |phase| {
        terminal.contains(&phase)
    });
    assert_eq!(
        value["phase"].as_str(),
        Some("generating"),
        "a detached generate --json must print the session document already in the generating phase"
    );
}

#[test]
fn a_waited_generate_in_json_mode_prints_one_terminal_document_and_event_lines() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jwait", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    let output = cli(cache.path())
        .args(["generate", "--wait", "jwait", "--json"])
        .timeout(Duration::from_secs(120))
        .output()
        .expect("generate --wait --json must run");
    let stdout = String::from_utf8(output.stdout).expect("stdout must be UTF-8");
    let documents: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("every stdout line must be JSON"))
        .collect();
    let stderr = String::from_utf8(output.stderr).expect("stderr must be UTF-8");
    let events: Vec<serde_json::Value> = stderr
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("stderr line is not JSON: {line:?}: {error}"))
        })
        .collect();
    let unnamed_events = events
        .iter()
        .filter(|event| event["event"].as_str().is_none())
        .count();
    assert_eq!(
        (
            documents.len(),
            documents[0]["phase"].as_str(),
            documents[0]["cards"]["items"]
                .as_array()
                .map(|items| items.len()),
            unnamed_events,
        ),
        (1, Some("published"), Some(1), 0),
        "generate --wait --json must print exactly one terminal document on stdout and only tagged NDJSON events on stderr"
    );
}

#[test]
fn result_items_in_json_mode_round_trip_into_a_new_build_session() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jround", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "jround"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let value = json_stdout(cli(cache.path()).args(["result", "jround", "--json"]));
    let reimport = serde_json::json!({ "entries": value["items"] });
    let cards = cache.path().join("reimport.json");
    fs::write(&cards, reimport.to_string()).expect("the reimport JSON must write");
    let reimported = json_stdout(cli(cache.path()).args([
        "new",
        "--build",
        cards.to_str().expect("reimport path is utf8"),
        "--id",
        "jround2",
        "--json",
    ]));
    assert_eq!(
        (
            reimported["ok"].as_bool(),
            reimported["session"].as_str(),
            reimported["candidates"]["items"][0]["term"].as_str(),
        ),
        (Some(true), Some("jround2"), Some("canard")),
        "result items must round-trip back into a fresh build session importing the same card"
    );
}

#[test]
fn changed_build_input_cannot_publish_a_previously_cached_sentence() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "original-build", CARDS_JSON);
    let cell = first_card_dir(cache.path());
    seed_artifacts(&cell);
    let mut revised: serde_json::Value = serde_json::from_str(CARDS_JSON).unwrap();
    revised["entries"][0]["target"]["sentence"] =
        serde_json::json!("Le canard traverse le jardin.");
    revised["entries"][0]["source"]["sentence"] = serde_json::json!("The duck crosses the garden.");
    revised["entries"][0]["target"]["lang"] = serde_json::json!("FR");
    revised["entries"][0]["source"]["lang"] = serde_json::json!("EN");
    understood_session(
        cache.path(),
        out.path(),
        "revised-build",
        &revised.to_string(),
    );
    let stale_audio = cell.join("audio.wav").exists();
    seed_artifacts(&cell);
    cli(cache.path())
        .args(["generate", "--wait", "revised-build"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    let result = json_stdout(cli(cache.path()).args(["result", "revised-build", "--json"]));
    assert_eq!(
        (
            stale_audio,
            &result["items"][0]["target"],
            &result["items"][0]["source"]
        ),
        (
            false,
            &revised["entries"][0]["target"],
            &revised["entries"][0]["source"]
        ),
        "a revised build kept old audio or exported a sentence different from its input"
    );
}

#[test]
fn a_refused_duplicate_session_cannot_replace_existing_card_metadata() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "existing-build", CARDS_JSON);
    let cell = first_card_dir(cache.path());
    seed_artifacts(&cell);
    let original = artifact_snapshot(&cell);
    let mut revised: serde_json::Value = serde_json::from_str(CARDS_JSON).unwrap();
    revised["entries"][0]["target"]["sentence"] = serde_json::json!("Le canard vole.");
    let input = cache.path().join("revised.json");
    fs::write(&input, revised.to_string()).unwrap();
    let output = cli(cache.path())
        .args([
            "new",
            "--build",
            input.to_str().unwrap(),
            "--id",
            "existing-build",
        ])
        .timeout(Duration::from_secs(10))
        .output()
        .expect("duplicate session attempt must exit");
    assert_eq!(
        (output.status.code(), artifact_snapshot(&cell)),
        (Some(2), original),
        "a refused duplicate session changed the existing card or its generated media"
    );
}

#[test]
fn ls_in_json_mode_lists_every_session_as_one_item() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jls", CARDS_JSON);
    let value = json_stdout(cli(cache.path()).args(["ls", "--json"]));
    assert_eq!(
        (
            value["sessions"][0]["id"].as_str(),
            value["sessions"][0]["phase"].as_str(),
            value["sessions"][0]["selected"].as_u64(),
        ),
        (Some("jls"), Some("understood"), Some(1)),
        "ls --json must list each session with its live phase and curation count"
    );
}

#[test]
fn cancelling_in_json_mode_returns_the_settled_document() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jcancel", CARDS_JSON);
    let value = json_stdout(cli(cache.path()).args(["cancel", "jcancel", "--json"]));
    assert_eq!(
        value["phase"].as_str(),
        Some("cancelled"),
        "cancel --json must return the document with the settled cancelled phase"
    );
}

#[test]
fn removing_in_json_mode_acknowledges_the_removed_id() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jrm", CARDS_JSON);
    let value = json_stdout(cli(cache.path()).args(["rm", "jrm", "--json"]));
    assert_eq!(
        (value["ok"].as_bool(), value["removed"].as_str()),
        (Some(true), Some("jrm")),
        "rm --json must acknowledge the removed session id"
    );
}

#[test]
fn removing_with_cache_deletes_every_visual_revision_for_the_card() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session_json(cache.path(), out.path(), "jpurge", CARDS_JSON);
    let cell = first_card_dir(cache.path());
    seed_artifacts(cell.as_path());
    let revision = "0000000000000000000000000000000000000000000000000000000000000000";
    let sibling = cell.join(VISUAL_DIRECTORY).join(revision);
    fs::create_dir_all(&sibling).expect("sibling visual directory must be seeded");
    fs::write(sibling.join("scene.json"), b"{}").expect("sibling scene must be seeded");
    fs::copy(fixture_jpeg(), sibling.join("picture.jpg")).expect("sibling picture must be seeded");
    let card = CardCell::new(
        cache.path().to_path_buf(),
        &LanguagePair::new("FR", "EN"),
        "canard",
        "a duck",
    )
    .cache();
    let guard = card
        .visual(revision)
        .expect("sibling revision must be valid")
        .hold_visual(Duration::ZERO)
        .expect("sibling revision must be leased");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_kamishibai"))
        .args(["rm", "jpurge", "--cache", "--json"])
        .env("KAMISHIBAI_CACHE", cache.path())
        .env("GEMINI_API_KEY", "offline-dummy-key")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("rm --cache must spawn");
    let started = Instant::now();
    let blocked = loop {
        if child
            .try_wait()
            .expect("rm --cache must remain observable")
            .is_some()
        {
            break false;
        }
        if started.elapsed() >= Duration::from_millis(100) {
            break true;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(guard);
    let output = child
        .wait_with_output()
        .expect("rm --cache must finish after the visual lease is released");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("rm --cache must return JSON");
    assert_eq!(
        (
            output.status.success(),
            blocked,
            value["removed"].as_str(),
            cell.exists(),
            cache.path().join("sessions/jpurge").exists(),
        ),
        (true, true, Some("jpurge"), false, false),
        "rm --cache must wait for sibling visual work before deleting every card revision"
    );
}

#[test]
fn a_missing_session_in_json_mode_prints_the_error_envelope_with_exit_three() {
    let cache = TempDir::new().expect("cache tempdir");
    let output = cli(cache.path())
        .args(["status", "ghost", "--json"])
        .output()
        .expect("status must run");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout must carry the error envelope");
    assert_eq!(
        (
            output.status.code(),
            value["ok"].as_bool(),
            value["error"]["code"].as_str(),
        ),
        (Some(3), Some(false), Some("not_found")),
        "a refusal in JSON mode must keep its exit code and put the envelope on stdout"
    );
}

#[test]
fn a_publication_io_failure_keeps_its_diagnostic_in_the_json_envelope() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let blocked = out.path().join("blocked-output");
    understood_session_json(cache.path(), &blocked, "save-failure", CARDS_JSON);
    let cell = first_card_dir(cache.path());
    seed_artifacts(&cell);
    let artifacts = artifact_snapshot(&cell);
    fs::write(&blocked, b"the output location is a file").expect("output blocker must be written");
    let output = cli(cache.path())
        .args(["generate", "save-failure", "--wait", "--json"])
        .timeout(Duration::from_secs(30))
        .output()
        .expect("cached generation must reach publication");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout must carry one JSON envelope");
    let saved: serde_json::Value = serde_json::from_slice(
        &fs::read(cache.path().join("sessions/save-failure/session.json"))
            .expect("failed session must be persisted"),
    )
    .expect("failed session must decode");
    assert_eq!(
        (
            output.status.code(),
            value["ok"].as_bool(),
            value["error"]["code"].as_str(),
            value["error"]["message"] == saved["error"],
            value["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("could not save your cards")),
            value["error"]["hint"]
                .as_str()
                .is_some_and(|hint| !hint.contains("connection") && !hint.contains("key")),
            artifact_snapshot(&cell) == artifacts,
        ),
        (
            Some(1),
            Some(false),
            Some("operational"),
            true,
            true,
            true,
            true
        ),
        "publication failure lost its actual diagnostic, blamed provider access, or changed cached cards"
    );
}

#[test]
fn an_all_failed_waited_run_in_json_mode_prints_the_envelope_not_a_document() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let gemini = failing_gemini();
    understood_session_json(cache.path(), out.path(), "jfail", CARDS_JSON);
    let output = cli_at(cache.path(), gemini.as_str())
        .args(["generate", "--wait", "jfail", "--json"])
        .timeout(Duration::from_secs(120))
        .output()
        .expect("generate --wait --json must run");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout must carry the error envelope");
    let stderr = String::from_utf8(output.stderr).expect("stderr must be UTF-8");
    let events: Vec<serde_json::Value> = stderr
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let warnings = events
        .iter()
        .filter(|event| event["event"].as_str() == Some("warning"))
        .count();
    let unnamed_events = events
        .iter()
        .filter(|event| event["event"].as_str().is_none())
        .count();
    assert_eq!(
        (
            output.status.code(),
            value["ok"].as_bool(),
            value["error"]["exit"].as_u64(),
            warnings > 0,
            unnamed_events,
            value["error"]["message"]
                .as_str()
                .is_some_and(|message| !message.contains("could not save your cards")),
            value["error"]["hint"]
                .as_str()
                .is_some_and(|hint| !hint.contains("connection") && !hint.contains("key")),
        ),
        (Some(1), Some(false), Some(1), true, 0, true, true),
        "an all-failed waited run in JSON mode must print one error envelope and tagged warning events"
    );
}

#[test]
fn combining_json_with_quiet_is_refused_with_the_usage_code() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path())
        .args(["status", "any", "-q", "--json"])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn cache_path_in_json_mode_prints_the_cache_document() {
    let cache = TempDir::new().expect("cache tempdir");
    let value = json_stdout(cli(cache.path()).args(["cache-path", "--json"]));
    assert_eq!(
        value["cache"].as_str(),
        cache.path().to_str(),
        "cache-path --json must carry the cache directory as a document field"
    );
}

#[test]
fn a_lone_session_resolves_when_the_id_is_omitted() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "solo", CARDS_JSON);
    let output = cli(cache.path())
        .args(["status"])
        .output()
        .expect("status must run");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert_eq!(
        (
            output.status.code(),
            stdout.contains("your session solo"),
            stdout.contains("understood"),
        ),
        (Some(0), true, true),
        "with one session an omitted id must resolve to it, naming it in the header"
    );
}

#[test]
fn an_unsettled_session_wins_resolution_over_a_published_one() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "older", CARDS_JSON);
    seed_artifacts(&first_card_dir(cache.path()));
    cli(cache.path())
        .args(["generate", "--wait", "older"])
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    understood_session(cache.path(), out.path(), "fresh", TWO_CARDS_JSON);
    let phase = cli(cache.path())
        .args(["status"])
        .output()
        .expect("status must run");
    assert_eq!(
        (
            phase.status.code(),
            String::from_utf8(phase.stdout)
                .expect("utf8")
                .contains("your session fresh"),
        ),
        (Some(0), true),
        "the single unfinished session must win resolution over a published one"
    );
}

#[test]
fn two_curatable_sessions_make_an_omitted_id_ambiguous() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "first", CARDS_JSON);
    understood_session(cache.path(), out.path(), "second", TWO_CARDS_JSON);
    let output = cli(cache.path())
        .args(["status"])
        .output()
        .expect("status must run");
    let stderr = String::from_utf8(output.stderr).expect("utf8");
    assert_eq!(
        (
            output.status.code(),
            stderr.contains("first") && stderr.contains("second"),
            stderr.contains("and "),
        ),
        (Some(5), true, false),
        "two unfinished sessions must exit 5 listing both, with no and-N-more line"
    );
}

#[test]
fn seven_sessions_print_the_newest_five_and_a_more_line() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    for index in 1..=7 {
        understood_session(
            cache.path(),
            out.path(),
            format!("s{index}").as_str(),
            CARDS_JSON,
        );
    }
    let output = cli(cache.path())
        .args(["generate"])
        .output()
        .expect("generate must run");
    let stderr = String::from_utf8(output.stderr).expect("utf8");
    let first_session_line = stderr.lines().nth(1).unwrap_or("");
    assert_eq!(
        (
            output.status.code(),
            stderr.lines().count(),
            first_session_line.starts_with("s7"),
            stderr.contains("and 2 more — kamishibai ls"),
        ),
        (Some(5), 7, true, true),
        "seven ambiguous sessions must list the newest five, newest first, plus an and-2-more line"
    );
}

#[test]
fn an_omitted_id_with_no_sessions_exits_with_the_not_found_code() {
    let cache = TempDir::new().expect("cache tempdir");
    cli(cache.path()).args(["status"]).assert().code(3);
}

#[test]
fn an_ambiguous_omitted_id_in_json_mode_carries_the_candidate_sessions() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "left", CARDS_JSON);
    understood_session(cache.path(), out.path(), "right", TWO_CARDS_JSON);
    let output = cli(cache.path())
        .args(["status", "--json"])
        .output()
        .expect("status must run");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout must carry the error envelope");
    assert_eq!(
        (
            output.status.code(),
            value["error"]["code"].as_str(),
            value["sessions"][0]["id"].as_str(),
            value["sessions"][1]["id"].as_str(),
        ),
        (Some(5), Some("ambiguous"), Some("right"), Some("left")),
        "an ambiguous omitted id in JSON mode must carry the candidates newest-first in the envelope"
    );
}

#[test]
fn result_without_an_id_on_an_unpublished_session_exits_not_ready() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    understood_session(cache.path(), out.path(), "pending", CARDS_JSON);
    let output = cli(cache.path())
        .args(["result"])
        .output()
        .expect("result must run");
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8(output.stderr)
                .expect("utf8")
                .contains("kamishibai generate pending"),
        ),
        (Some(4), true),
        "result without an id on an unpublished session must exit 4 naming the resolved session"
    );
}

/// Build a cards JSON carrying `count` distinct entries.
fn many_cards_json(count: usize) -> String {
    let entries = (0..count)
        .map(|index| {
            format!(
                r#"{{
      "term": "mot-{index:03}",
      "meaning": "a word",
      "pronunciation": "mo",
      "transcription": "lə mo",
      "importance": 5,
      "source": {{
        "sentence": "The word number {index} appears here.",
        "lang": "en",
        "highlight": "word",
        "hint": "a unit of language",
        "context": "language and study"
      }},
      "target": {{ "sentence": "Le mot numéro {index} apparaît ici.", "lang": "fr" }}
    }}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",\n    ");
    format!("{{\n  \"entries\": [\n    {entries}\n  ]\n}}")
}

#[test]
fn invoking_new_with_too_many_words_exits_with_the_usage_code() {
    let cache = TempDir::new().expect("cache tempdir");
    let mut command = cli(cache.path());
    command.arg("new");
    for index in 0..=MAX_INTAKE_WORDS {
        command.args(["--word", &format!("word-{index:03}")]);
    }
    command.assert().code(2);
}

#[test]
fn importing_more_cards_than_the_ceiling_exits_with_the_usage_code() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let cards = cache.path().join("too-many.json");
    fs::write(&cards, many_cards_json(MAX_PLAN_CARDS + 1)).expect("the cards JSON must write");
    cli(cache.path())
        .args([
            "new",
            "--build",
            cards.to_str().expect("cards path is utf8"),
            "--out",
            out.path().to_str().expect("out path is utf8"),
        ])
        .assert()
        .code(2);
}

#[test]
fn importing_exactly_the_card_ceiling_is_accepted() {
    let cache = TempDir::new().expect("cache tempdir");
    let out = TempDir::new().expect("output tempdir");
    let cards = cache.path().join("full.json");
    fs::write(&cards, many_cards_json(MAX_PLAN_CARDS)).expect("the cards JSON must write");
    cli(cache.path())
        .args([
            "new",
            "--build",
            cards.to_str().expect("cards path is utf8"),
            "--out",
            out.path().to_str().expect("out path is utf8"),
        ])
        .assert()
        .success();
}
