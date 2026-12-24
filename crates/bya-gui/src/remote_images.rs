// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Fetches a message's remote images using a shared HTTP keep-alive pool,
//! bounded memory + disk caching, and progressive streaming delivery.
//!
//! Requests carry no cookies, no Referer and a generic User-Agent. Only
//! image responses are kept (by Content-Type or, for servers that send
//! `application/octet-stream`, by magic bytes), with per-image and
//! per-message size caps so a hostile message cannot exhaust memory.

use crate::html_view::InlineImages;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

/// Largest single image kept.
const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
/// Largest total kept for one message.
const MAX_TOTAL_BYTES: usize = 48 * 1024 * 1024;
/// Parallel downloads.
const WORKERS: usize = 10;
/// Bounded in-memory cache across opened messages.
const MAX_MEM_CACHE_BYTES: usize = 96 * 1024 * 1024;
const MAX_MEM_CACHE_ENTRIES: usize = 512;
/// Bounded on-disk cache (`<profile>/image-cache/`).
const MAX_DISK_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const DISK_PRUNE_EVERY_WRITES: usize = 32;

pub struct FetchResult {
    /// Absolute URL → (content type, bytes).
    pub images: InlineImages,
    /// URLs that failed, timed out, were too large or were not images.
    pub failed: usize,
}

/// Progressive event emitted by [`fetch_streaming`] as each image settles.
pub enum FetchEvent {
    Loaded {
        url: String,
        ctype: String,
        data: Vec<u8>,
    },
    Failed,
    Done,
}

struct MemoryCache {
    map: HashMap<String, (String, Vec<u8>)>,
    order: VecDeque<String>,
    bytes: usize,
}

impl MemoryCache {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
        }
    }

    fn get(&mut self, url: &str) -> Option<(String, Vec<u8>)> {
        let val = self.map.get(url)?.clone();
        // Refresh recency (bounded queue <= 512 entries, O(n) is negligible).
        if let Some(pos) = self.order.iter().position(|u| u == url) {
            self.order.remove(pos);
            self.order.push_back(url.to_string());
        }
        Some(val)
    }

    fn insert(&mut self, url: String, ctype: String, data: Vec<u8>) {
        let entry_bytes = data.len();
        if entry_bytes == 0 || entry_bytes as u64 > MAX_IMAGE_BYTES || entry_bytes > MAX_MEM_CACHE_BYTES / 2 {
            return;
        }
        if let Some((_, old)) = self.map.remove(&url) {
            self.bytes = self.bytes.saturating_sub(old.len());
            if let Some(pos) = self.order.iter().position(|u| u == &url) {
                self.order.remove(pos);
            }
        }
        while (self.bytes + entry_bytes > MAX_MEM_CACHE_BYTES || self.map.len() >= MAX_MEM_CACHE_ENTRIES)
            && !self.order.is_empty()
        {
            if let Some(oldest) = self.order.pop_front() {
                if let Some((_, old)) = self.map.remove(&oldest) {
                    self.bytes = self.bytes.saturating_sub(old.len());
                }
            }
        }
        self.bytes += entry_bytes;
        self.order.push_back(url.clone());
        self.map.insert(url, (ctype, data));
    }
}

fn mem_cache() -> &'static Mutex<MemoryCache> {
    static CACHE: OnceLock<Mutex<MemoryCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(MemoryCache::new()))
}

fn is_global_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let o = v4.octets();
            let cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
            let benchmarking = o[0] == 198 && (18..=19).contains(&o[1]);
            let doc = (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113);
            let reserved = o[0] >= 240;
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_documentation()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !cgnat
                && !benchmarking
                && !doc
                && !reserved
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_global_ip(std::net::IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            let unique_local = (segs[0] & 0xfe00) == 0xfc00;
            let link_local = (segs[0] & 0xffc0) == 0xfe80;
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && !unique_local
                && !link_local
        }
    }
}

fn validate_remote_url(url: &reqwest::Url, allow_loopback: bool) -> bool {
    use std::net::ToSocketAddrs;
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    let port = url.port_or_known_default().unwrap_or(80);
    if let Ok(ip) = clean_host.parse::<std::net::IpAddr>() {
        return is_global_ip(ip) || (allow_loopback && ip.is_loopback());
    }
    let Ok(addrs) = (clean_host, port).to_socket_addrs() else {
        return false;
    };
    let mut saw = false;
    for addr in addrs {
        saw = true;
        let ip = addr.ip();
        if !is_global_ip(ip) && !(allow_loopback && ip.is_loopback()) {
            return false;
        }
    }
    saw
}

fn is_safe_raster_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" | "image/bmp"
    )
}

fn build_client(allow_loopback: bool) -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (compatible; Bya Mail)")
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(8))
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            if let Some(prev) = attempt.previous().last() {
                if prev.scheme() == "https" && attempt.url().scheme() == "http" {
                    return attempt.error("refusing insecure https to http redirect");
                }
            }
            if !validate_remote_url(attempt.url(), allow_loopback) {
                return attempt.error("blocked redirect to non-public address");
            }
            attempt.follow()
        }))
        .referer(false)
        .build()
        .ok()
}

fn shared_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: OnceLock<Option<reqwest::blocking::Client>> = OnceLock::new();
    CLIENT.get_or_init(|| build_client(false)).as_ref()
}

/// On-disk cache directory for remote images inside a Bya profile.
pub fn cache_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("image-cache")
}

/// Split `urls` into those already hot in the in-memory cache and those
/// that still need a disk-cache lookup or network request.
pub fn split_memory_cached(urls: &[String]) -> (InlineImages, Vec<String>) {
    let mut hits = InlineImages::new();
    let mut misses = Vec::new();
    let Ok(mut cache) = mem_cache().lock() else {
        return (hits, urls.to_vec());
    };
    for url in urls {
        match cache.get(url) {
            Some(img) => {
                hits.insert(url.clone(), img);
            }
            None => misses.push(url.clone()),
        }
    }
    (hits, misses)
}

/// Fetch `urls` progressively: checks disk cache first, then downloads
/// misses over a shared HTTP keep-alive pool, emitting each image as soon
/// as it is ready. Always finishes with [`FetchEvent::Done`].
pub fn fetch_streaming(urls: Vec<String>, disk_dir: Option<PathBuf>, tx: Sender<FetchEvent>) {
    fetch_streaming_with(urls, disk_dir, tx, shared_client(), false);
}

fn fetch_streaming_with(
    urls: Vec<String>,
    disk_dir: Option<PathBuf>,
    tx: Sender<FetchEvent>,
    client: Option<&reqwest::blocking::Client>,
    allow_loopback: bool,
) {
    if urls.is_empty() {
        let _ = tx.send(FetchEvent::Done);
        return;
    }
    let Some(client) = client else {
        for _ in &urls {
            let _ = tx.send(FetchEvent::Failed);
        }
        let _ = tx.send(FetchEvent::Done);
        return;
    };
    let worker_count = urls.len().min(WORKERS).max(1);
    let queue = Arc::new(Mutex::new(urls));
    let total = Arc::new(Mutex::new(0usize));
    let disk_dir = disk_dir.map(Arc::new);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let queue = queue.clone();
            let total = total.clone();
            let disk_dir = disk_dir.clone();
            let tx = tx.clone();
            scope.spawn(move || {
                while let Some(url) = queue.lock().ok().and_then(|mut q| q.pop()) {
                    let from_mem = mem_cache().lock().ok().and_then(|mut c| c.get(&url));
                    let (fetched, fresh_from_net) = if let Some(img) = from_mem {
                        (Some(img), false)
                    } else if let Some(img) =
                        disk_dir.as_deref().and_then(|dir| read_disk_cache(dir, &url))
                    {
                        (Some(img), false)
                    } else {
                        (fetch_one_checked(client, &url, allow_loopback), true)
                    };
                    let accepted = fetched.filter(|(_, data)| {
                        let mut t = total.lock().unwrap_or_else(|e| e.into_inner());
                        if *t + data.len() > MAX_TOTAL_BYTES {
                            return false;
                        }
                        *t += data.len();
                        true
                    });
                    match accepted {
                        Some((ctype, data)) => {
                            if fresh_from_net {
                                if let Ok(mut c) = mem_cache().lock() {
                                    c.insert(url.clone(), ctype.clone(), data.clone());
                                }
                                if let Some(dir) = disk_dir.as_deref() {
                                    write_disk_cache(dir, &url, &ctype, &data);
                                }
                            } else if let Ok(mut c) = mem_cache().lock() {
                                c.insert(url.clone(), ctype.clone(), data.clone());
                            }
                            let _ = tx.send(FetchEvent::Loaded { url, ctype, data });
                        }
                        None => {
                            let _ = tx.send(FetchEvent::Failed);
                        }
                    }
                }
            });
        }
    });
    let _ = tx.send(FetchEvent::Done);
}

/// Download `urls` (absolute http(s)) and wait for all results.
#[cfg_attr(not(test), allow(dead_code))]
pub fn fetch_all(urls: Vec<String>) -> FetchResult {
    fetch_all_with(urls, shared_client(), false)
}

fn fetch_all_with(
    urls: Vec<String>,
    client: Option<&reqwest::blocking::Client>,
    allow_loopback: bool,
) -> FetchResult {
    let (tx, rx) = std::sync::mpsc::channel();
    fetch_streaming_with(urls, None, tx, client, allow_loopback);
    let mut out = FetchResult {
        images: InlineImages::new(),
        failed: 0,
    };
    while let Ok(ev) = rx.recv() {
        match ev {
            FetchEvent::Loaded { url, ctype, data } => {
                out.images.insert(url, (ctype, data));
            }
            FetchEvent::Failed => out.failed += 1,
            FetchEvent::Done => break,
        }
    }
    out
}

fn fetch_one_checked(
    client: &reqwest::blocking::Client,
    url: &str,
    allow_loopback: bool,
) -> Option<(String, Vec<u8>)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !validate_remote_url(&parsed, allow_loopback) {
        return None;
    }
    let resp = client.get(parsed).header("Accept", "image/*").send().ok()?;
    if !resp.status().is_success() || resp.content_length().is_some_and(|n| n > MAX_IMAGE_BYTES) {
        return None;
    }
    let declared = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let mut data = Vec::new();
    resp.take(MAX_IMAGE_BYTES + 1).read_to_end(&mut data).ok()?;
    if data.is_empty() || data.len() as u64 > MAX_IMAGE_BYTES {
        return None;
    }
    let ctype = sniff_image(&data)
        .filter(|m| is_safe_raster_mime(m))
        .map(str::to_string)
        .or_else(|| is_safe_raster_mime(&declared).then_some(declared))?;
    Some((ctype, data))
}

/// Stable 128-bit hex key for a URL (no extra crates needed). Exact URL
/// is also stored in the file header and verified on read.
fn cache_key(url: &str) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4 ^ (url.len() as u64);
    for (i, b) in url.bytes().enumerate() {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= (b as u64).rotate_left((i as u32) & 7);
        h2 = h2.wrapping_mul(0x9e3779b97f4a7c15);
    }
    format!("{h1:016x}{h2:016x}")
}

fn read_disk_cache(dir: &Path, url: &str) -> Option<(String, Vec<u8>)> {
    const MAX_HEADER_BYTES: u64 = 16 * 1024;
    let path = dir.join(format!("{}.img", cache_key(url)));
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > MAX_IMAGE_BYTES + MAX_HEADER_BYTES {
        return None;
    }
    let f = std::fs::File::open(&path).ok()?;
    let mut raw = Vec::new();
    f.take(MAX_IMAGE_BYTES + MAX_HEADER_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_IMAGE_BYTES + MAX_HEADER_BYTES {
        return None;
    }
    let nl1 = raw.iter().position(|&b| b == b'\n')?;
    let stored_url = std::str::from_utf8(&raw[..nl1]).ok()?;
    if stored_url != url {
        return None;
    }
    let rest = &raw[nl1 + 1..];
    let nl2 = rest.iter().position(|&b| b == b'\n')?;
    let ctype = std::str::from_utf8(&rest[..nl2]).ok()?.to_string();
    let data = rest[nl2 + 1..].to_vec();
    if data.is_empty() || data.len() as u64 > MAX_IMAGE_BYTES || !is_safe_raster_mime(&ctype) {
        return None;
    }
    Some((ctype, data))
}

fn write_disk_cache(dir: &Path, url: &str, ctype: &str, data: &[u8]) {
    if url.contains('\n')
        || ctype.contains('\n')
        || !is_safe_raster_mime(ctype)
        || data.is_empty()
        || data.len() as u64 > MAX_IMAGE_BYTES
    {
        return;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);
    let key = cache_key(url);
    let final_path = dir.join(format!("{key}.img"));
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!("{key}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp_path)?;
        f.write_all(url.as_bytes())?;
        f.write_all(b"\n")?;
        f.write_all(ctype.as_bytes())?;
        f.write_all(b"\n")?;
        f.write_all(data)?;
        f.flush()
    })();
    if write_res.is_ok() {
        if std::fs::rename(&tmp_path, &final_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return;
        }
        static WRITES: AtomicUsize = AtomicUsize::new(0);
        static BYTES_SINCE_PRUNE: AtomicUsize = AtomicUsize::new(0);
        let written = BYTES_SINCE_PRUNE.fetch_add(data.len(), Ordering::Relaxed) + data.len();
        if WRITES.fetch_add(1, Ordering::Relaxed) % DISK_PRUNE_EVERY_WRITES == 0
            || written as u64 >= MAX_DISK_CACHE_BYTES / 8
        {
            BYTES_SINCE_PRUNE.store(0, Ordering::Relaxed);
            prune_disk_cache(dir);
        }
    } else {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

fn prune_disk_cache(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if ext == Some("tmp") {
            if let Ok(meta) = entry.metadata() {
                if meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age > Duration::from_secs(300))
                {
                    let _ = std::fs::remove_file(&path);
                }
            }
            continue;
        }
        if ext != Some("img") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let len = meta.len();
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total += len;
            entries.push((path, len, modified));
        }
    }
    if total <= MAX_DISK_CACHE_BYTES {
        return;
    }
    entries.sort_by_key(|(_, _, m)| *m);
    for (path, len, _) in entries {
        if total <= MAX_DISK_CACHE_BYTES * 3 / 4 {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Image type from magic bytes.
pub fn sniff_image(data: &[u8]) -> Option<&'static str> {
    let starts = |m: &[u8]| data.starts_with(m);
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if starts(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("image/gif")
    } else if data.len() > 12 && starts(b"RIFF") && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if starts(b"BM") {
        Some("image/bmp")
    } else {
        let head = String::from_utf8_lossy(&data[..data.len().min(512)]).to_ascii_lowercase();
        let trimmed = head.trim_start();
        let is_svg = trimmed.starts_with("<svg")
            || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"));
        is_svg.then_some("image/svg+xml")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_common_formats() {
        assert_eq!(sniff_image(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(sniff_image(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(sniff_image(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(
            sniff_image(b"<?xml version=\"1.0\"?><svg xmlns=\"\">"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff_image(b"<html>not an image</html>"), None);
    }

    #[test]
    fn fetches_from_local_server_and_rejects_non_images() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut s = stream.unwrap();
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let (ctype, body): (&str, &[u8]) = if req.starts_with("GET /a.png") {
                    // Wrong declared type: sniffing wins.
                    ("application/octet-stream", b"\x89PNG\r\n\x1a\nxx")
                } else {
                    ("text/html", b"<html>login page</html>")
                };
                assert!(!req.to_ascii_lowercase().contains("referer"));
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(body);
            }
        });
        let a = format!("http://127.0.0.1:{port}/a.png");
        let b = format!("http://127.0.0.1:{port}/b.png");
        let client = build_client(true);
        let r = fetch_all_with(vec![a.clone(), b], client.as_ref(), true);
        assert_eq!(r.failed, 1);
        assert_eq!(
            r.images.get(&a).map(|(t, d)| (t.as_str(), d.len())),
            Some(("image/png", 10))
        );
        // Default client must block loopback/private/metadata URLs (SSRF protection).
        let uncached_loopback = format!("http://127.0.0.1:{port}/c.png");
        assert_eq!(fetch_all(vec![uncached_loopback]).failed, 1);
        for blocked in [
            "http://127.0.0.1/x.png",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/x.png",
            "http://192.168.1.1/x.png",
            "http://100.64.0.1/x.png",
            "http://[::1]/x.png",
            "http://[::ffff:127.0.0.1]/x.png",
            "file:///etc/passwd",
        ] {
            let u = reqwest::Url::parse(blocked).unwrap();
            assert!(!validate_remote_url(&u, false), "must block {blocked}");
        }
    }

    #[test]
    fn disk_cache_round_trips_and_verifies_url() {
        let dir = std::env::temp_dir().join(format!(
            "bya-img-cache-test-{}",
            std::time::SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let url = "https://example.test/logo.png";
        let bytes = b"\x89PNG\r\n\x1a\nhello";
        write_disk_cache(&dir, url, "image/png", bytes);
        assert_eq!(
            read_disk_cache(&dir, url),
            Some(("image/png".to_string(), bytes.to_vec()))
        );
        assert_eq!(read_disk_cache(&dir, "https://example.test/other.png"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_serves_disk_cache_without_network() {
        let dir = std::env::temp_dir().join(format!(
            "bya-img-stream-test-{}",
            std::time::SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Unreachable port proves the hit came from disk cache.
        let url = "http://127.0.0.1:1/cached-stream.png".to_string();
        let bytes = b"\x89PNG\r\n\x1a\ncached".to_vec();
        write_disk_cache(&dir, &url, "image/png", &bytes);
        let (tx, rx) = std::sync::mpsc::channel();
        fetch_streaming(vec![url.clone()], Some(dir.clone()), tx);
        let mut loaded = Vec::new();
        let mut saw_done = false;
        while let Ok(ev) = rx.recv() {
            match ev {
                FetchEvent::Loaded { url, ctype, data } => loaded.push((url, ctype, data)),
                FetchEvent::Done => {
                    saw_done = true;
                    break;
                }
                FetchEvent::Failed => panic!("expected cache hit"),
            }
        }
        assert!(saw_done);
        assert_eq!(loaded, vec![(url, "image/png".to_string(), bytes)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
