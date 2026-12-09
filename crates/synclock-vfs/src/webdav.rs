//! Cross-platform zero-driver loopback WebDAV server (`127.0.0.1:<port>`) for Windows
//! (`\\127.0.0.1@<port>\DavWWWRoot\synclock\...` via built-in Microsoft-signed `mrxdav.sys`) plus
//! static on-disk fallback helpers.
//!
//! Serves `pak01_dir.vpk` and `pak01_XXX.vpk` directly from `VirtualVpkBank` at both `/` and
//! `/synclock/` (with optional `/DavWWWRoot` prefix) with `Cache-Control: no-store` and full
//! HTTP `Range: bytes=start-end` support so Windows never requires third-party kernel minifilter
//! drivers (no WinFsp/Dokan).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::Result;
use crate::layout::VirtualVpkBank;

const STREAM_SLICE_BYTES: usize = 256 * 1024;
const MAX_DRAIN_REQ_BODY_BYTES: u64 = 64 * 1024;

pub struct LoopbackWebDavHandle {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LoopbackWebDavHandle {
    pub fn unc_root(&self) -> String {
        format!(r"\\127.0.0.1@{}\DavWWWRoot", self.addr.port())
    }

    pub fn unc_synclock_dir(&self) -> String {
        format!(r"\\127.0.0.1@{}\DavWWWRoot\synclock", self.addr.port())
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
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

/// Starts a read-only loopback WebDAV server bound to `127.0.0.1:<port>` (pass `0` for ephemeral port).
pub fn spawn_loopback_webdav(
    bank: Arc<VirtualVpkBank>,
    port: u16,
) -> Result<LoopbackWebDavHandle> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let join = thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let b = Arc::clone(&bank);
                    thread::spawn(move || {
                        let _ = handle_connection(stream, &b);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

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
    let tmp = target_dir.join("pak01_dir.vpk.tmp");
    if let Err(e) = std::fs::write(&tmp, bank.dir_vpk_bytes.as_slice()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::rename(&tmp, target_dir.join("pak01_dir.vpk")) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn handle_connection(mut stream: TcpStream, bank: &VirtualVpkBank) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);

    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");

    let mut range_header: Option<String> = None;
    let mut depth_header = String::from("1");
    let mut content_length: u64 = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let k_low = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if k_low == "range" {
                range_header = Some(val.to_string());
            } else if k_low == "depth" {
                depth_header = val.to_string();
            } else if k_low == "content-length"
                && let Ok(parsed) = val.parse::<u64>()
            {
                content_length = parsed;
            }
        }
    }

    // Drain small request bodies (e.g., Windows WebClient PROPFIND XML payloads) before responding
    // so closing the socket never triggers a TCP RST on Windows loopback.
    if content_length > 0 {
        let to_drain = content_length.min(MAX_DRAIN_REQ_BODY_BYTES);
        let mut sink = std::io::sink();
        let _ = std::io::copy(&mut reader.by_ref().take(to_drain), &mut sink);
    }

    let resolved = resolve_dav_target(bank, raw_target);

    match method {
        "OPTIONS" => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n\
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
                write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )?;
                stream.flush()?;
                let _ = stream.shutdown(Shutdown::Write);
                return Ok(());
            };
            let xml = build_propfind_xml(bank, &target, &depth_header);
            write!(
                stream,
                "HTTP/1.1 207 Multi-Status\r\n\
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
                resource: DavResource::File {
                    total_size, kind, ..
                },
                ..
            }) => {
                let (status, start, len) = if let Some(r_hdr) = range_header.as_deref() {
                    let Some((s, e)) = parse_range(r_hdr, total_size) else {
                        write!(
                            stream,
                            "HTTP/1.1 416 Range Not Satisfiable\r\n\
                             Content-Range: bytes */{total_size}\r\n\
                             Content-Length: 0\r\n\
                             Connection: close\r\n\r\n"
                        )?;
                        stream.flush()?;
                        let _ = stream.shutdown(Shutdown::Write);
                        return Ok(());
                    };
                    ("206 Partial Content", s, (e - s + 1) as usize)
                } else {
                    ("200 OK", 0, total_size as usize)
                };

                if status.starts_with("206") {
                    let end_inc = start + (len as u64) - 1;
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\n\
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
                            let s = start as usize;
                            let e = (s + len).min(bank.dir_vpk_bytes.len());
                            stream.write_all(&bank.dir_vpk_bytes[s..e])?;
                        }
                        VirtualFileKind::Chunk(idx) => {
                            let mut pos = start;
                            let mut remaining = len;
                            while remaining > 0 {
                                let step = remaining.min(STREAM_SLICE_BYTES);
                                let data = bank.read_chunk(idx, pos, step);
                                if data.is_empty() {
                                    break;
                                }
                                stream.write_all(&data)?;
                                pos += data.len() as u64;
                                remaining = remaining.saturating_sub(data.len());
                            }
                        }
                    }
                }
            }
            Some(ResolvedTarget {
                resource: DavResource::Root | DavResource::SynclockDir,
                ..
            }) if method == "HEAD" => {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\n\
                     Cache-Control: no-store\r\n\
                     Content-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                )?;
            }
            _ => {
                write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )?;
            }
        },
        _ => {
            write!(
                stream,
                "HTTP/1.1 405 Method Not Allowed\r\n\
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
    SynclockDir,
    File {
        canonical_name: String,
        in_synclock_dir: bool,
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

fn resolve_dav_target(bank: &VirtualVpkBank, raw_target: &str) -> Option<ResolvedTarget> {
    let path = extract_request_path(raw_target);
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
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
        [only] if only.eq_ignore_ascii_case("synclock") => Some(ResolvedTarget {
            dav_prefix,
            resource: DavResource::SynclockDir,
        }),
        [file_name] => {
            let (canonical_name, total_size, kind) = resolve_vpk_filename(bank, file_name)?;
            Some(ResolvedTarget {
                dav_prefix,
                resource: DavResource::File {
                    canonical_name,
                    in_synclock_dir: false,
                    total_size,
                    kind,
                },
            })
        }
        [dir, file_name] if dir.eq_ignore_ascii_case("synclock") => {
            let (canonical_name, total_size, kind) = resolve_vpk_filename(bank, file_name)?;
            Some(ResolvedTarget {
                dav_prefix,
                resource: DavResource::File {
                    canonical_name,
                    in_synclock_dir: true,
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

fn parse_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    // Reject multi-range specs for simplicity (Windows mrxdav only requests single ranges).
    if spec.contains(',') {
        return None;
    }
    let (s_str, e_str) = spec.split_once('-')?;
    let s_trim = s_str.trim();
    let e_trim = e_str.trim();

    if s_trim.is_empty() {
        // Suffix byte range: `bytes=-N`
        let suffix: u64 = e_trim.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }

    let start: u64 = s_trim.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_trim.is_empty() {
        total - 1
    } else {
        e_trim.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn build_propfind_xml(bank: &VirtualVpkBank, target: &ResolvedTarget, depth: &str) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">",
    );
    let prefix = target.dav_prefix.as_str();
    let include_children = depth.trim() != "0";

    match &target.resource {
        DavResource::Root => {
            let root_href = if prefix.is_empty() {
                "/".to_string()
            } else {
                format!("{prefix}/")
            };
            push_collection_prop(&mut xml, &root_href, "DavWWWRoot");
            if include_children {
                push_collection_prop(&mut xml, &format!("{prefix}/synclock/"), "synclock");
                push_file_prop(
                    &mut xml,
                    &format!("{prefix}/pak01_dir.vpk"),
                    "pak01_dir.vpk",
                    bank.dir_vpk_bytes.len() as u64,
                );
                for c in &bank.chunks {
                    push_file_prop(
                        &mut xml,
                        &format!("{prefix}/{}", c.file_name),
                        &c.file_name,
                        c.total_size,
                    );
                }
            }
        }
        DavResource::SynclockDir => {
            push_collection_prop(&mut xml, &format!("{prefix}/synclock/"), "synclock");
            if include_children {
                push_file_prop(
                    &mut xml,
                    &format!("{prefix}/synclock/pak01_dir.vpk"),
                    "pak01_dir.vpk",
                    bank.dir_vpk_bytes.len() as u64,
                );
                for c in &bank.chunks {
                    push_file_prop(
                        &mut xml,
                        &format!("{prefix}/synclock/{}", c.file_name),
                        &c.file_name,
                        c.total_size,
                    );
                }
            }
        }
        DavResource::File {
            canonical_name,
            in_synclock_dir,
            total_size,
            ..
        } => {
            let href = if *in_synclock_dir {
                format!("{prefix}/synclock/{canonical_name}")
            } else {
                format!("{prefix}/{canonical_name}")
            };
            push_file_prop(&mut xml, &href, canonical_name, *total_size);
        }
    }

    xml.push_str("</D:multistatus>");
    xml
}

fn push_collection_prop(xml: &mut String, href: &str, display_name: &str) {
    xml.push_str(&format!(
        "<D:response>\
         <D:href>{href}</D:href>\
         <D:propstat>\
           <D:prop>\
             <D:displayname>{display_name}</D:displayname>\
             <D:resourcetype><D:collection/></D:resourcetype>\
             <D:creationdate>1970-01-01T00:00:00Z</D:creationdate>\
             <D:getlastmodified>Thu, 01 Jan 1970 00:00:00 GMT</D:getlastmodified>\
           </D:prop>\
           <D:status>HTTP/1.1 200 OK</D:status>\
         </D:propstat>\
         </D:response>"
    ));
}

fn push_file_prop(xml: &mut String, href: &str, display_name: &str, size: u64) {
    xml.push_str(&format!(
        "<D:response>\
         <D:href>{href}</D:href>\
         <D:propstat>\
           <D:prop>\
             <D:displayname>{display_name}</D:displayname>\
             <D:resourcetype/>\
             <D:getcontentlength>{size}</D:getcontentlength>\
             <D:creationdate>1970-01-01T00:00:00Z</D:creationdate>\
             <D:getlastmodified>Thu, 01 Jan 1970 00:00:00 GMT</D:getlastmodified>\
           </D:prop>\
           <D:status>HTTP/1.1 200 OK</D:status>\
         </D:propstat>\
         </D:response>"
    ));
}
