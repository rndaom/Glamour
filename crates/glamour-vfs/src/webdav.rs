//! Cross-platform zero-driver loopback WebDAV server (`127.0.0.1:<port>`) for Windows
//! (`\\127.0.0.1@<port>\DavWWWRoot\glamour\...` via built-in Microsoft-signed `mrxdav.sys`) plus
//! static on-disk fallback helpers.
//!
//! Serves `pak01_dir.vpk` and `pak01_XXX.vpk` directly from `VirtualVpkBank` at both `/` and
//! `/glamour/` (with optional `/DavWWWRoot` prefix) with `Cache-Control: no-store`, dynamic
//! `ETag`/`Last-Modified`/`Date` headers, `Expect: 100-continue`, bounded request parsing, and
//! HTTP `Range: bytes=start-end` support.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Result;
use crate::layout::VirtualVpkBank;

const STREAM_SLICE_BYTES: usize = 256 * 1024;
const MAX_REQ_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_COUNT: usize = 64;
const MAX_REQ_BODY_BYTES: u64 = 64 * 1024;
const MAX_CONCURRENT_CONNS: usize = 32;

static DIR_VPK_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct LoopbackWebDavHandle {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LoopbackWebDavHandle {
    pub fn unc_root(&self) -> String {
        format!(r"\\127.0.0.1@{}\DavWWWRoot", self.addr.port())
    }

    pub fn unc_glamour_dir(&self) -> String {
        format!(r"\\127.0.0.1@{}\DavWWWRoot\glamour", self.addr.port())
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(250));
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for LoopbackWebDavHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

struct ConnCountGuard(Arc<AtomicUsize>);

impl Drop for ConnCountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Starts a read-only loopback WebDAV server bound to `127.0.0.1:<port>` (pass `0` for ephemeral port).
pub fn spawn_loopback_webdav(
    bank: Arc<VirtualVpkBank>,
    port: u16,
) -> Result<LoopbackWebDavHandle> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let active_conns = Arc::new(AtomicUsize::new(0));

    let join = thread::Builder::new()
        .name("glamour-webdav-accept".into())
        .spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        let prev = active_conns.fetch_add(1, Ordering::AcqRel);
                        if prev >= MAX_CONCURRENT_CONNS {
                            active_conns.fetch_sub(1, Ordering::AcqRel);
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                            let _ = write!(
                                stream,
                                "HTTP/1.1 503 Service Unavailable\r\n\
                                 Content-Length: 0\r\n\
                                 Connection: close\r\n\r\n"
                            );
                            let _ = stream.flush();
                            let _ = stream.shutdown(Shutdown::Both);
                            continue;
                        }
                        let b = Arc::clone(&bank);
                        let conns = Arc::clone(&active_conns);
                        let spawned = thread::Builder::new()
                            .name("glamour-webdav-conn".into())
                            .spawn(move || {
                                let _guard = ConnCountGuard(conns);
                                let _ = handle_connection(stream, &b);
                            });
                        if spawned.is_err() {
                            active_conns.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::ConnectionReset
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        eprintln!("[glamour-webdav] transient accept error (retrying): {e}");
                        thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        })?;

    Ok(LoopbackWebDavHandle {
        addr,
        stop,
        join: Some(join),
    })
}

/// Fallback materializer for systems where neither FUSE nor WebClient WebDAV is available:
/// writes raw `bank.dir_vpk_bytes` directly to `target_dir/pak01_dir.vpk`.
pub fn materialize_dir_vpk_to_disk(
    bank: &VirtualVpkBank,
    target_dir: impl AsRef<Path>,
) -> Result<()> {
    let target_dir = target_dir.as_ref();
    std::fs::create_dir_all(target_dir)?;
    let pid = std::process::id();
    let seq = DIR_VPK_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = target_dir.join(format!("pak01_dir.vpk.tmp.{pid}.{seq}"));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bank.dir_vpk_bytes.as_slice())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, target_dir.join("pak01_dir.vpk")) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

enum BoundedLine {
    Line(String),
    Eof,
    TooLong,
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut buf: Vec<u8> = Vec::with_capacity(128);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            return Ok(BoundedLine::Line(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Ok(BoundedLine::TooLong);
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(BoundedLine::Line(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }
        if buf.len().saturating_add(available.len()) > max_bytes {
            let consumed = available.len();
            reader.consume(consumed);
            return Ok(BoundedLine::TooLong);
        }
        buf.extend_from_slice(available);
        let consumed = available.len();
        reader.consume(consumed);
    }
}

fn send_simple_status(stream: &mut TcpStream, status: &str, extra_headers: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\n\
         {extra_headers}\
         Content-Length: 0\r\n\
         Connection: close\r\n\r\n"
    )?;
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

fn handle_connection(mut stream: TcpStream, bank: &VirtualVpkBank) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    let req_line = match read_bounded_line(&mut reader, MAX_REQ_LINE_BYTES)? {
        BoundedLine::Eof => return Ok(()),
        BoundedLine::TooLong => {
            return send_simple_status(&mut stream, "414 URI Too Long", "");
        }
        BoundedLine::Line(s) => s,
    };
    let mut parts = req_line.split_whitespace();
    let Some(method) = parts.next() else {
        return send_simple_status(&mut stream, "400 Bad Request", "");
    };
    let Some(raw_target) = parts.next() else {
        return send_simple_status(&mut stream, "400 Bad Request", "");
    };

    let mut range_header: Option<String> = None;
    let mut depth_header = String::from("1");
    let mut content_length: u64 = 0;
    let mut expect_continue = false;
    let mut header_count = 0usize;

    loop {
        let line = match read_bounded_line(&mut reader, MAX_HEADER_LINE_BYTES)? {
            BoundedLine::Eof => break,
            BoundedLine::TooLong => {
                return send_simple_status(&mut stream, "431 Request Header Fields Too Large", "");
            }
            BoundedLine::Line(s) => s,
        };
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADER_COUNT {
            return send_simple_status(&mut stream, "431 Request Header Fields Too Large", "");
        }
        if let Some((k, v)) = line.split_once(':') {
            let k_low = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if k_low == "range" {
                range_header = Some(val.to_string());
            } else if k_low == "depth" {
                depth_header = val.to_string();
            } else if k_low == "content-length" {
                match val.parse::<u64>() {
                    Ok(parsed) => content_length = parsed,
                    Err(_) => return send_simple_status(&mut stream, "400 Bad Request", ""),
                }
            } else if k_low == "expect" && val.to_ascii_lowercase().contains("100-continue") {
                expect_continue = true;
            }
        }
    }

    if content_length > MAX_REQ_BODY_BYTES {
        return send_simple_status(&mut stream, "413 Payload Too Large", "");
    }

    // Honor `Expect: 100-continue` before draining request bodies (prevents 5s WinHTTP PROPFIND hangs).
    if expect_continue && content_length > 0 {
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        stream.flush()?;
    }

    // Drain small request bodies (e.g., Windows WebClient PROPFIND XML payloads) before responding
    // so closing the socket never triggers a TCP RST on Windows loopback.
    if content_length > 0 {
        let mut sink = std::io::sink();
        let _ = std::io::copy(&mut reader.by_ref().take(content_length), &mut sink);
    }

    let state_ver = bank.state_version();
    let lm_secs = bank.last_modified_unix_secs();
    let date_secs = unix_now_secs().max(lm_secs);
    let date_hdr = format_http_date(date_secs);
    let lm_hdr = format_http_date(lm_secs);
    let resolved = resolve_dav_target(bank, raw_target);

    match method {
        "OPTIONS" => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n\
                 Date: {date_hdr}\r\n\
                 DAV: 1\r\n\
                 MS-Author-Via: DAV\r\n\
                 Allow: OPTIONS, PROPFIND, HEAD, GET\r\n\
                 Cache-Control: no-store\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n"
            )?;
        }
        "PROPFIND" => {
            let Some(target) = resolved else {
                return send_simple_status(
                    &mut stream,
                    "404 Not Found",
                    &format!("Date: {date_hdr}\r\n"),
                );
            };
            if depth_header.trim().eq_ignore_ascii_case("infinity") {
                let err_xml = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                               <D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>";
                write!(
                    stream,
                    "HTTP/1.1 403 Forbidden\r\n\
                     Date: {date_hdr}\r\n\
                     Content-Type: application/xml; charset=\"utf-8\"\r\n\
                     Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{}",
                    err_xml.len(),
                    err_xml
                )?;
                stream.flush()?;
                let _ = stream.shutdown(Shutdown::Write);
                return Ok(());
            }
            let etag = resource_etag(&target.resource, state_ver);
            let xml = build_propfind_xml(bank, &target, &depth_header, state_ver, lm_secs);
            write!(
                stream,
                "HTTP/1.1 207 Multi-Status\r\n\
                 Date: {date_hdr}\r\n\
                 Last-Modified: {lm_hdr}\r\n\
                 ETag: {etag}\r\n\
                 Content-Type: application/xml; charset=\"utf-8\"\r\n\
                 Cache-Control: no-store, no-cache, must-revalidate\r\n\
                 Pragma: no-cache\r\n\
                 Expires: 0\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{}",
                xml.len(),
                xml
            )?;
        }
        "HEAD" | "GET" => match resolved {
            Some(ResolvedTarget {
                resource:
                    ref res @ DavResource::File {
                        total_size, kind, ..
                    },
                ..
            }) => {
                let (status, start, len): (&str, u64, u64) =
                    if let Some(r_hdr) = range_header.as_deref() {
                        match parse_range(r_hdr, total_size) {
                            RangeDecision::Single(s, e) => {
                                ("206 Partial Content", s, e.saturating_sub(s).saturating_add(1))
                            }
                            RangeDecision::FullBody => ("200 OK", 0, total_size),
                            RangeDecision::Unsatisfiable => {
                                return send_simple_status(
                                    &mut stream,
                                    "416 Range Not Satisfiable",
                                    &format!(
                                        "Date: {date_hdr}\r\nContent-Range: bytes */{total_size}\r\n"
                                    ),
                                );
                            }
                        }
                    } else {
                        ("200 OK", 0, total_size)
                    };

                // For chunk GETs, wait on HeroSyncGate and capture a single consistent hero state
                // snapshot BEFORE emitting ETag/Last-Modified so responses never stamp pre-swap
                // validators on post-swap bytes or tear across >256 KiB slices.
                let (chunk_snapshot, resp_ver, resp_lm_secs) = match (method, kind) {
                    ("GET", VirtualFileKind::Chunk(idx)) if len > 0 => {
                        if let Some((snap, ver, lm)) =
                            bank.begin_chunk_stream_read(idx, start, len)
                        {
                            (Some(snap), ver, lm)
                        } else {
                            (None, state_ver, lm_secs)
                        }
                    }
                    _ => (None, state_ver, lm_secs),
                };
                let resp_date_hdr = format_http_date(unix_now_secs().max(resp_lm_secs));
                let resp_lm_hdr = format_http_date(resp_lm_secs);
                let etag = resource_etag(res, resp_ver);

                if status.starts_with("206") {
                    let end_inc = start.saturating_add(len).saturating_sub(1);
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\n\
                         Date: {resp_date_hdr}\r\n\
                         Last-Modified: {resp_lm_hdr}\r\n\
                         ETag: {etag}\r\n\
                         Accept-Ranges: bytes\r\n\
                         Cache-Control: no-store, no-cache, must-revalidate\r\n\
                         Pragma: no-cache\r\n\
                         Expires: 0\r\n\
                         Content-Range: bytes {start}-{end_inc}/{total_size}\r\n\
                         Content-Length: {len}\r\n\
                         Connection: close\r\n\r\n"
                    )?;
                } else {
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\n\
                         Date: {resp_date_hdr}\r\n\
                         Last-Modified: {resp_lm_hdr}\r\n\
                         ETag: {etag}\r\n\
                         Accept-Ranges: bytes\r\n\
                         Cache-Control: no-store, no-cache, must-revalidate\r\n\
                         Pragma: no-cache\r\n\
                         Expires: 0\r\n\
                         Content-Length: {len}\r\n\
                         Connection: close\r\n\r\n"
                    )?;
                }

                if method == "GET" && len > 0 {
                    match kind {
                        VirtualFileKind::DirVpk => {
                            if let Ok(s) = usize::try_from(start)
                                && s < bank.dir_vpk_bytes.len()
                            {
                                let len_usize = usize::try_from(len).unwrap_or(usize::MAX);
                                let e = s.saturating_add(len_usize).min(bank.dir_vpk_bytes.len());
                                stream.write_all(&bank.dir_vpk_bytes[s..e])?;
                            }
                        }
                        VirtualFileKind::Chunk(idx) => {
                            let mut pos = start;
                            let mut remaining = len;
                            while remaining > 0 {
                                let step = remaining.min(STREAM_SLICE_BYTES as u64) as usize;
                                let data = if let Some(ref snap) = chunk_snapshot {
                                    bank.read_chunk_from_snapshot(idx, snap, pos, step)
                                } else {
                                    bank.read_chunk(idx, pos, step)
                                };
                                if data.is_empty() {
                                    break;
                                }
                                stream.write_all(&data)?;
                                pos = pos.saturating_add(data.len() as u64);
                                remaining = remaining.saturating_sub(data.len() as u64);
                            }
                        }
                    }
                }
            }
            Some(ResolvedTarget {
                resource: ref res @ (DavResource::Root | DavResource::GlamourDir),
                ..
            }) => {
                let etag = resource_etag(res, state_ver);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\n\
                     Date: {date_hdr}\r\n\
                     Last-Modified: {lm_hdr}\r\n\
                     ETag: {etag}\r\n\
                     Allow: OPTIONS, PROPFIND, HEAD, GET\r\n\
                     Cache-Control: no-store\r\n\
                     Content-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                )?;
            }
            None => {
                return send_simple_status(
                    &mut stream,
                    "404 Not Found",
                    &format!("Date: {date_hdr}\r\n"),
                );
            }
        },
        _ => {
            write!(
                stream,
                "HTTP/1.1 405 Method Not Allowed\r\n\
                 Date: {date_hdr}\r\n\
                 Allow: OPTIONS, PROPFIND, HEAD, GET\r\n\
                 Content-Length: 0\r\n\
                 Connection: close\r\n\r\n"
            )?;
        }
    }
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VirtualFileKind {
    DirVpk,
    Chunk(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DavResource {
    Root,
    GlamourDir,
    File {
        canonical_name: String,
        in_glamour_dir: bool,
        total_size: u64,
        kind: VirtualFileKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedTarget {
    /// Optional leading `"/DavWWWRoot"` prefix preserved from the request URL.
    dav_prefix: String,
    resource: DavResource,
}

fn resource_etag(resource: &DavResource, state_ver: u64) -> String {
    match resource {
        DavResource::Root => format!("\"glamour-root-v{state_ver}\""),
        DavResource::GlamourDir => format!("\"glamour-dircol-v{state_ver}\""),
        DavResource::File {
            kind: VirtualFileKind::DirVpk,
            total_size,
            ..
        } => format!("\"glamour-dir-v{state_ver}-{total_size}\""),
        DavResource::File {
            kind: VirtualFileKind::Chunk(idx),
            ..
        } => format!("\"glamour-c{:03}-v{state_ver}\"", idx + 1),
    }
}

fn extract_request_path(raw_target: &str) -> &str {
    let without_query = raw_target.split('?').next().unwrap_or("/");
    if let Some(rest) = without_query
        .strip_prefix("http://")
        .or_else(|| without_query.strip_prefix("https://"))
    {
        match rest.find('/') {
            Some(idx) => &rest[idx..],
            None => "/",
        }
    } else {
        without_query
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_segment(seg: &str) -> Option<String> {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.contains('\0') || decoded.contains('/') || decoded.contains('\\') {
        return None;
    }
    Some(decoded)
}

fn resolve_dav_target(bank: &VirtualVpkBank, raw_target: &str) -> Option<ResolvedTarget> {
    let path = extract_request_path(raw_target);
    let mut segments: Vec<String> = Vec::new();
    for raw_seg in path.split('/') {
        if raw_seg.is_empty() {
            continue;
        }
        let seg = percent_decode_segment(raw_seg)?;
        if seg == "." {
            continue;
        }
        if seg == ".." || seg.is_empty() {
            return None;
        }
        segments.push(seg);
    }

    let mut dav_prefix = String::new();
    let mut rest = segments.as_slice();
    if let Some((first, tail)) = rest.split_first()
        && first.eq_ignore_ascii_case("davwwwroot")
    {
        dav_prefix = format!("/{first}");
        rest = tail;
    }

    match rest {
        [] => Some(ResolvedTarget {
            dav_prefix,
            resource: DavResource::Root,
        }),
        [only] if only.eq_ignore_ascii_case("glamour") => Some(ResolvedTarget {
            dav_prefix,
            resource: DavResource::GlamourDir,
        }),
        [file_name] => {
            let (canonical_name, total_size, kind) = resolve_vpk_filename(bank, file_name)?;
            Some(ResolvedTarget {
                dav_prefix,
                resource: DavResource::File {
                    canonical_name,
                    in_glamour_dir: false,
                    total_size,
                    kind,
                },
            })
        }
        [dir, file_name] if dir.eq_ignore_ascii_case("glamour") => {
            let (canonical_name, total_size, kind) = resolve_vpk_filename(bank, file_name)?;
            Some(ResolvedTarget {
                dav_prefix,
                resource: DavResource::File {
                    canonical_name,
                    in_glamour_dir: true,
                    total_size,
                    kind,
                },
            })
        }
        _ => None,
    }
}

fn resolve_vpk_filename(
    bank: &VirtualVpkBank,
    fname: &str,
) -> Option<(String, u64, VirtualFileKind)> {
    if fname.eq_ignore_ascii_case("pak01_dir.vpk") {
        return Some((
            "pak01_dir.vpk".to_string(),
            bank.dir_vpk_bytes.len() as u64,
            VirtualFileKind::DirVpk,
        ));
    }
    for (i, chunk) in bank.chunks.iter().enumerate() {
        if chunk.file_name.eq_ignore_ascii_case(fname) {
            return Some((
                chunk.file_name.clone(),
                chunk.total_size,
                VirtualFileKind::Chunk(i),
            ));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeDecision {
    Single(u64, u64),
    FullBody,
    Unsatisfiable,
}

fn parse_range(header: &str, total: u64) -> RangeDecision {
    let trimmed = header.trim();
    if trimmed.len() < 6 || !trimmed.as_bytes()[..6].eq_ignore_ascii_case(b"bytes=") {
        // Unknown range unit: ignore Range header and return 200 OK per RFC 9110 §14.2.
        return RangeDecision::FullBody;
    }
    let spec = &trimmed[6..];
    // Multi-range requests fall back to 200 OK full body per RFC 9110 §14.2.
    if spec.contains(',') {
        return RangeDecision::FullBody;
    }
    if total == 0 {
        return RangeDecision::Unsatisfiable;
    }
    let Some((s_str, e_str)) = spec.split_once('-') else {
        return RangeDecision::Unsatisfiable;
    };
    let s_trim = s_str.trim();
    let e_trim = e_str.trim();

    if s_trim.is_empty() {
        // Suffix byte range: `bytes=-N`
        let Ok(suffix) = e_trim.parse::<u64>() else {
            return RangeDecision::Unsatisfiable;
        };
        if suffix == 0 {
            return RangeDecision::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeDecision::Single(start, total - 1);
    }

    let Ok(start) = s_trim.parse::<u64>() else {
        return RangeDecision::Unsatisfiable;
    };
    if start >= total {
        return RangeDecision::Unsatisfiable;
    }
    let end = if e_trim.is_empty() {
        total - 1
    } else {
        let Ok(parsed_end) = e_trim.parse::<u64>() else {
            return RangeDecision::Unsatisfiable;
        };
        parsed_end.min(total - 1)
    };
    if end < start {
        return RangeDecision::Unsatisfiable;
    }
    RangeDecision::Single(start, end)
}

fn build_propfind_xml(
    bank: &VirtualVpkBank,
    target: &ResolvedTarget,
    depth: &str,
    state_ver: u64,
    lm_secs: u64,
) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">",
    );
    let prefix = target.dav_prefix.as_str();
    let include_children = depth.trim() != "0";
    let created_iso = format_iso8601_utc(bank.created_unix_secs());
    let lm_http = format_http_date(lm_secs);
    let dir_vpk_len = bank.dir_vpk_bytes.len() as u64;
    let dir_vpk_etag = format!("\"glamour-dir-v{state_ver}-{dir_vpk_len}\"");
    let root_etag = format!("\"glamour-root-v{state_ver}\"");
    let glamour_etag = format!("\"glamour-dircol-v{state_ver}\"");

    match &target.resource {
        DavResource::Root => {
            let root_href = if prefix.is_empty() {
                "/".to_string()
            } else {
                format!("{prefix}/")
            };
            push_collection_prop(
                &mut xml,
                &root_href,
                "DavWWWRoot",
                &created_iso,
                &lm_http,
                &root_etag,
            );
            if include_children {
                push_collection_prop(
                    &mut xml,
                    &format!("{prefix}/glamour/"),
                    "glamour",
                    &created_iso,
                    &lm_http,
                    &glamour_etag,
                );
                push_file_prop(
                    &mut xml,
                    &format!("{prefix}/pak01_dir.vpk"),
                    "pak01_dir.vpk",
                    dir_vpk_len,
                    &created_iso,
                    &lm_http,
                    &dir_vpk_etag,
                );
                for (idx, c) in bank.chunks.iter().enumerate() {
                    let etag = format!("\"glamour-c{:03}-v{state_ver}\"", idx + 1);
                    push_file_prop(
                        &mut xml,
                        &format!("{prefix}/{}", c.file_name),
                        &c.file_name,
                        c.total_size,
                        &created_iso,
                        &lm_http,
                        &etag,
                    );
                }
            }
        }
        DavResource::GlamourDir => {
            push_collection_prop(
                &mut xml,
                &format!("{prefix}/glamour/"),
                "glamour",
                &created_iso,
                &lm_http,
                &glamour_etag,
            );
            if include_children {
                push_file_prop(
                    &mut xml,
                    &format!("{prefix}/glamour/pak01_dir.vpk"),
                    "pak01_dir.vpk",
                    dir_vpk_len,
                    &created_iso,
                    &lm_http,
                    &dir_vpk_etag,
                );
                for (idx, c) in bank.chunks.iter().enumerate() {
                    let etag = format!("\"glamour-c{:03}-v{state_ver}\"", idx + 1);
                    push_file_prop(
                        &mut xml,
                        &format!("{prefix}/glamour/{}", c.file_name),
                        &c.file_name,
                        c.total_size,
                        &created_iso,
                        &lm_http,
                        &etag,
                    );
                }
            }
        }
        DavResource::File {
            canonical_name,
            in_glamour_dir,
            total_size,
            ..
        } => {
            let href = if *in_glamour_dir {
                format!("{prefix}/glamour/{canonical_name}")
            } else {
                format!("{prefix}/{canonical_name}")
            };
            let etag = resource_etag(&target.resource, state_ver);
            push_file_prop(
                &mut xml,
                &href,
                canonical_name,
                *total_size,
                &created_iso,
                &lm_http,
                &etag,
            );
        }
    }

    xml.push_str("</D:multistatus>");
    xml
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn push_collection_prop(
    xml: &mut String,
    href: &str,
    display_name: &str,
    created_iso: &str,
    lm_http: &str,
    etag: &str,
) {
    let href_esc = xml_escape(href);
    let name_esc = xml_escape(display_name);
    let etag_esc = xml_escape(etag);
    xml.push_str(&format!(
        "<D:response>\
         <D:href>{href_esc}</D:href>\
         <D:propstat>\
           <D:prop>\
             <D:displayname>{name_esc}</D:displayname>\
             <D:resourcetype><D:collection/></D:resourcetype>\
             <D:creationdate>{created_iso}</D:creationdate>\
             <D:getlastmodified>{lm_http}</D:getlastmodified>\
             <D:getetag>{etag_esc}</D:getetag>\
           </D:prop>\
           <D:status>HTTP/1.1 200 OK</D:status>\
         </D:propstat>\
         </D:response>"
    ));
}

fn push_file_prop(
    xml: &mut String,
    href: &str,
    display_name: &str,
    size: u64,
    created_iso: &str,
    lm_http: &str,
    etag: &str,
) {
    let href_esc = xml_escape(href);
    let name_esc = xml_escape(display_name);
    let etag_esc = xml_escape(etag);
    xml.push_str(&format!(
        "<D:response>\
         <D:href>{href_esc}</D:href>\
         <D:propstat>\
           <D:prop>\
             <D:displayname>{name_esc}</D:displayname>\
             <D:resourcetype/>\
             <D:getcontentlength>{size}</D:getcontentlength>\
             <D:creationdate>{created_iso}</D:creationdate>\
             <D:getlastmodified>{lm_http}</D:getlastmodified>\
             <D:getetag>{etag_esc}</D:getetag>\
           </D:prop>\
           <D:status>HTTP/1.1 200 OK</D:status>\
         </D:propstat>\
         </D:response>"
    ));
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_secs_to_utc(secs: u64) -> (i64, u32, u32, u32, u32, u32, usize) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = (rem / 3600) as u32;
    let min = ((rem % 3600) / 60) as u32;
    let sec = (rem % 60) as u32;
    let wday = (days + 4).rem_euclid(7) as usize;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32, hour, min, sec, wday)
}

pub(crate) fn format_http_date(secs: u64) -> String {
    const WDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day, hour, min, sec, wday) = unix_secs_to_utc(secs);
    let mon = MONTHS[(month.saturating_sub(1) as usize).min(11)];
    format!(
        "{}, {:02} {} {:04} {:02}:{:02}:{:02} GMT",
        WDAYS[wday], day, mon, year, hour, min, sec
    )
}

pub(crate) fn format_iso8601_utc(secs: u64) -> String {
    let (year, month, day, hour, min, sec, _) = unix_secs_to_utc(secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}
