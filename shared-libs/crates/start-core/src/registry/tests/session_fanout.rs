//! Resident memory and CPU time of the registry under subscription load, over real encrypted
//! sessions. Run each case alone; resident memory is the process's:
//! `cargo test --features=test -p start-core --lib registry::tests::session::fanout -- --ignored --nocapture --test-threads=1`

use std::sync::Arc;
use std::time::Instant;

use patch_db::json_ptr::JsonPointer;

use super::*;
use crate::registry::mirror::{IndexMirrors, IndexView, index_mirror};

const MIB: u64 = 1 << 20;

fn resident() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("VmRSS:"))
        .unwrap();
    line["VmRSS:".len()..]
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse::<u64>()
        .unwrap()
        * 1024
}

/// Resident memory after returning freed heap to the system, which leaves what is still live.
fn trimmed() -> u64 {
    unsafe { libc::malloc_trim(0) };
    resident()
}

fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    ticks as f64 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64
}

async fn settle() {
    tokio::time::sleep(Duration::from_secs(3)).await;
}

/// A registry whose `/index` dump is about `bytes` long, made of packages of about 20 KiB each,
/// and the URL of its session endpoint.
async fn registry(
    bytes: u64,
) -> (
    tempfile::TempDir,
    RegistryContext,
    Signer,
    Url,
    NonDetachingJoinHandle<()>,
) {
    let (temp, ctx, _admin, reader, _) = fixture().await;
    let packages: JsonPointer = "/index/package/packages".parse().unwrap();
    let mut index = ctx.db.dump(&packages).await.value;
    let (_, info) = crate::registry::package::index::tests::version_info_signed_by(1);
    let mut version = to_value(&info).unwrap();
    version["releaseNotes"] = json!("x".repeat(20_000));
    let template =
        json!({ "authorized": {}, "categories": [], "versions": { "1.0.0:0": version } });
    let each = serde_json::to_vec(&template).unwrap().len() as u64;
    for n in 0..bytes / each {
        index[&*format!("copy-{n}")] = template.clone();
    }
    ctx.db.put(&packages, &index).await.unwrap();
    let (url, task) = session_server(ctx.clone()).await;
    (temp, ctx, reader, url, task)
}

fn subscribe_request() -> Value {
    json!({"jsonrpc":"2.0","rpcstream":"1.0","id":1,"method":"db.subscribe","params":{"pointer":"/index","osVersion":"0.4.1.3"}})
}

/// Subscribers that send their request and never read.
async fn stalled(url: &Url, reader: &Signer, count: u64) -> Vec<EncryptedSocket> {
    let mut sockets = Vec::new();
    for _ in 0..count {
        let mut socket = encrypted(&rpc_ws_url(url), reader).await;
        socket
            .send(LogicalMessage::Text(subscribe_request().to_string().into()))
            .await
            .unwrap();
        sockets.push(socket);
    }
    sockets
}

/// Subscribers that read everything, counting the messages they receive.
async fn reading(
    url: &Url,
    reader: &Signer,
    count: u64,
) -> (
    Vec<NonDetachingJoinHandle<()>>,
    Arc<std::sync::atomic::AtomicU64>,
) {
    let received = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut tasks = Vec::new();
    for _ in 0..count {
        let mut socket = encrypted(&rpc_ws_url(url), reader).await;
        let initial = call(&mut socket, subscribe_request()).await;
        assert!(initial.get("error").is_none(), "{initial}");
        let received = received.clone();
        tasks.push(
            tokio::spawn(async move {
                while let Some(Ok(message)) = socket.next().await {
                    if matches!(message, LogicalMessage::Text(_)) {
                        received.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            })
            .into(),
        );
    }
    (tasks, received)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measurement; run alone with --nocapture"]
async fn fanout_cold_dumps_to_stalled_readers() {
    for (bytes, count) in [(MIB, 16), (MIB, 64), (8 * MIB, 16), (8 * MIB, 64)] {
        let (_temp, ctx, reader, url, _server) = registry(bytes).await;
        if count == 16 {
            std::println!(
                "index of {} packages",
                ctx.db
                    .dump(&"/index/package/packages".parse::<JsonPointer>().unwrap())
                    .await
                    .value
                    .as_object()
                    .unwrap()
                    .len()
            );
        }
        let warm = stalled(&url, &reader, 1).await;
        settle().await;
        let (before, cpu) = (resident(), cpu_seconds());
        let started = Instant::now();
        let sockets = stalled(&url, &reader, count).await;
        settle().await;
        let grown = resident().saturating_sub(before);
        std::println!(
            "cold dumps, stalled readers: dump {} MiB × {count}: {:.1} MiB resident growth \
             ({:.0} KiB per subscriber), {:.2} s CPU over {:.1} s",
            bytes / MIB,
            grown as f64 / MIB as f64,
            grown as f64 / count as f64 / 1024.0,
            cpu_seconds() - cpu,
            started.elapsed().as_secs_f64(),
        );
        drop((warm, sockets));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measurement; run alone with --nocapture"]
async fn fanout_cold_dumps_to_reading_clients() {
    for (bytes, count) in [(MIB, 16), (MIB, 64), (8 * MIB, 16), (8 * MIB, 64)] {
        let (_temp, _ctx, reader, url, _server) = registry(bytes).await;
        let (before, cpu) = (resident(), cpu_seconds());
        let started = Instant::now();
        let (tasks, _) = reading(&url, &reader, count).await;
        std::println!(
            "cold dumps, reading clients: dump {} MiB × {count}: {:.1} MiB resident growth, \
             {:.2} s CPU over {:.1} s (server and clients share the process)",
            bytes / MIB,
            resident().saturating_sub(before) as f64 / MIB as f64,
            cpu_seconds() - cpu,
            started.elapsed().as_secs_f64(),
        );
        drop(tasks);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measurement; run alone with --nocapture"]
async fn fanout_live_revisions() {
    const REVISIONS: u64 = 200;
    for (bytes, count) in [(MIB, 16), (MIB, 64), (8 * MIB, 64)] {
        let (_temp, ctx, reader, url, _server) = registry(bytes).await;
        let (tasks, received) = reading(&url, &reader, count).await;
        let initial = received.load(std::sync::atomic::Ordering::Relaxed);
        settle().await;
        let (before, cpu) = (trimmed(), cpu_seconds());
        let started = Instant::now();
        for n in 0..REVISIONS {
            ctx.db
                .put(
                    &"/index/description".parse::<JsonPointer>().unwrap(),
                    &n.to_string(),
                )
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(120), async {
            while received.load(std::sync::atomic::Ordering::Relaxed) < initial + REVISIONS * count
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let grown = resident().saturating_sub(before);
        std::println!(
            "live fan-out: dump {} MiB, {REVISIONS} revisions × {count} subscribers: \
             {:.1} MiB resident growth, {:.1} MiB after trimming freed heap, {:.2} s CPU over {:.1} s",
            bytes / MIB,
            grown as f64 / MIB as f64,
            trimmed().saturating_sub(before) as f64 / MIB as f64,
            cpu_seconds() - cpu,
            started.elapsed().as_secs_f64(),
        );
        drop(tasks);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "measurement; run alone with --nocapture"]
async fn restart_replay_of_the_retained_window() {
    for (bytes, revisions) in [(MIB, 1000), (MIB, 4000), (8 * MIB, 1000)] {
        let (temp, ctx, _reader, _url, _server) = registry(bytes).await;
        for n in 0..revisions {
            ctx.db
                .put(
                    &"/index/description".parse::<JsonPointer>().unwrap(),
                    &n.to_string(),
                )
                .await
                .unwrap();
        }
        let path = temp.path().join("registry.db");
        drop((ctx, _server));
        let (before, cpu) = (resident(), cpu_seconds());
        let started = Instant::now();
        let main = loop {
            match PatchDb::open(&path).await {
                Ok(db) => break TypedPatchDb::<RegistryDatabase>::load_unchecked(db),
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };
        let (floor, tip) = main.window().await;
        let opened = started.elapsed();
        let mirrors = IndexMirrors::default();
        let view = index_mirror(&mirrors, &main, None, IndexView::default(), temp.path())
            .await
            .unwrap();
        std::println!(
            "restart replay: dump {} MiB, window of {} revisions: open {:.2} s, view {:.2} s, \
             {:.1} MiB resident growth, {:.2} s CPU",
            bytes / MIB,
            tip - floor,
            opened.as_secs_f64(),
            (started.elapsed() - opened).as_secs_f64(),
            resident().saturating_sub(before) as f64 / MIB as f64,
            cpu_seconds() - cpu,
        );
        drop((view, mirrors, main));
    }
}
