//! The optional online optimizer. **Off by default.** This is the only code in the program that
//! can send an image anywhere; it runs only when the user enabled a service, accepted the upload
//! notice (`external.consent`) and selected the reduced-quality mode.
//!
//! Plain Windows WinHTTP is used (system certificates and proxy settings, no extra libraries).
//! The service is described by data, not code, so any API of the "send the picture, get a smaller
//! picture back" kind can be configured: TinyPNG is a built-in preset.
//!
//! Safety rules enforced here: HTTPS only (plain HTTP only to this computer, for testing); redirects
//! are never followed, so the key cannot be forwarded to another host; the result address must be on
//! the same host as the service; response sizes are capped; the key is stored encrypted with Windows
//! DPAPI (readable only by this Windows account) or read from an environment variable, and is never
//! logged.

use crate::config::{AuthStyle, External, ResponseStyle, ServiceUrl, parse_service_url};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::time::Duration;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

/// Largest answer accepted from a service (the optimized image), and for the small JSON reply.
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 1024 * 1024;
const ENTROPY: &[u8] = b"MediaCompact external service key v1";

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

// ---------- key storage (Windows DPAPI) ----------

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len().is_multiple_of(2) && s.is_ascii())
        .then(|| {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
                .collect()
        })
        .flatten()
}

/// Encrypts `key` for the current Windows account; the result is safe to keep in `config.json`.
pub fn protect_key(key: &str) -> Result<String, String> {
    let (input, entropy) = (blob(key.as_bytes()), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: valid blobs; the output buffer is freed with LocalFree after copying.
    unsafe {
        let ok = CryptProtectData(
            &input,
            std::ptr::null(),
            &entropy,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        );
        if ok == 0 {
            return Err("Windows could not protect the key".into());
        }
        let hexed = hex(std::slice::from_raw_parts(out.pbData, out.cbData as usize));
        LocalFree(out.pbData.cast());
        Ok(hexed)
    }
}

fn unprotect_key(hexed: &str) -> Option<String> {
    let data = unhex(hexed)?;
    let (input, entropy) = (blob(&data), blob(ENTROPY));
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: as above.
    unsafe {
        let ok = CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            &entropy,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        );
        if ok == 0 {
            return None;
        }
        let key =
            String::from_utf8(std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec())
                .ok();
        LocalFree(out.pbData.cast());
        key
    }
}

/// The key to use: the environment variable if set, else the stored (protected) one.
pub fn resolve_key(ex: &External) -> Option<String> {
    if !ex.api_key_env.is_empty()
        && let Ok(v) = std::env::var(&ex.api_key_env)
        && !v.trim().is_empty()
    {
        return Some(v.trim().to_string());
    }
    unprotect_key(&ex.api_key_protected).filter(|k| !k.is_empty())
}

// ---------- minimal WinHTTP client ----------

pub struct Response {
    pub status: u32,
    /// Raw header block (status line and `Name: value` lines).
    pub headers: String,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.lines().find_map(|l| {
            let (n, v) = l.split_once(':')?;
            n.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle came from a successful WinHttp* open call.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn request(
    method: &str,
    url: &ServiceUrl,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
    max_body: usize,
) -> Result<Response, String> {
    let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: standard WinHTTP call sequence; every handle is closed by `Handle::drop`, every
    // string is NUL-terminated and outlives the call that uses it.
    unsafe {
        let agent = wide("MediaCompact");
        let session = Handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("cannot start the network session".into());
        }
        WinHttpSetTimeouts(session.0, 10_000, 15_000, ms, ms);
        let host = wide(&url.host);
        let conn = Handle(WinHttpConnect(session.0, host.as_ptr(), url.port, 0));
        if conn.0.is_null() {
            return Err(format!("cannot reach {}", url.host));
        }
        let (verb, path) = (wide(method), wide(&url.path));
        let flags = if url.https { WINHTTP_FLAG_SECURE } else { 0 };
        let req = Handle(WinHttpOpenRequest(
            conn.0,
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        ));
        if req.0.is_null() {
            return Err("cannot create the request".into());
        }
        // Never follow redirects: the API key must not travel to another host.
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&raw const never).cast(),
            4,
        );
        for (name, value) in headers {
            let line = wide(&format!("{name}: {value}"));
            WinHttpAddRequestHeaders(
                req.0,
                line.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }
        let ptr = if body.is_empty() {
            std::ptr::null()
        } else {
            body.as_ptr().cast()
        };
        if WinHttpSendRequest(
            req.0,
            std::ptr::null(),
            0,
            ptr,
            body.len() as u32,
            body.len() as u32,
            0,
        ) == 0
            || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0
        {
            return Err(format!(
                "no answer from {} (check the address, your connection and any proxy)",
                url.host
            ));
        }
        let mut status = 0u32;
        let mut size = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&raw mut status).cast(),
            &mut size,
            std::ptr::null_mut(),
        );
        // The header block is UTF-16; ask for the size first.
        let mut hsize = 0u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            std::ptr::null_mut(),
            &mut hsize,
            std::ptr::null_mut(),
        );
        let mut hbuf = vec![0u16; hsize as usize / 2 + 1];
        let mut hlen = (hbuf.len() * 2) as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            hbuf.as_mut_ptr().cast(),
            &mut hlen,
            std::ptr::null_mut(),
        );
        let headers_text = String::from_utf16_lossy(&hbuf[..(hlen as usize / 2).min(hbuf.len())])
            .replace('\0', "\n");
        let mut data = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(req.0, &mut avail) == 0 || avail == 0 {
                break;
            }
            if data.len() + avail as usize > max_body {
                return Err("the answer is larger than the allowed size".into());
            }
            let start = data.len();
            data.resize(start + avail as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(req.0, data[start..].as_mut_ptr().cast(), avail, &mut read) == 0 {
                return Err("the connection broke while reading the answer".into());
            }
            data.truncate(start + read as usize);
        }
        Ok(Response {
            status,
            headers: headers_text,
            body: data,
        })
    }
}

// ---------- the provider protocol ----------

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn auth_headers(ex: &External, key: &str) -> Vec<(String, String)> {
    match ex.auth {
        AuthStyle::Basic => vec![(
            "Authorization".into(),
            format!("Basic {}", base64(format!("api:{key}").as_bytes())),
        )],
        AuthStyle::Bearer => vec![("Authorization".into(), format!("Bearer {key}"))],
        AuthStyle::Header => vec![(ex.auth_header.clone(), key.to_string())],
        AuthStyle::None => Vec::new(),
    }
}

fn explain(status: u32) -> String {
    match status {
        401 | 403 => format!("the service rejected the API key (HTTP {status})"),
        429 => "the service says the monthly limit is used up (HTTP 429)".into(),
        415 => "the service does not accept this image type (HTTP 415)".into(),
        s => format!("the service answered HTTP {s}"),
    }
}

/// Follows a JSON path like `output.url` or `results.0.url`.
fn json_field(body: &[u8], path: &str) -> Option<String> {
    let mut v: &serde_json::Value = &serde_json::from_slice(body).ok()?;
    for part in path.split('.') {
        v = match part.parse::<usize>() {
            Ok(i) if v.is_array() => v.get(i)?,
            _ => v.get(part)?,
        };
    }
    v.as_str().map(str::to_string)
}

/// Resolves the result address and requires it to be on the same host as the service.
fn result_url(raw: &str, service: &ServiceUrl) -> Result<ServiceUrl, String> {
    if raw.starts_with('/') {
        return Ok(ServiceUrl {
            path: raw.to_string(),
            ..service.clone()
        });
    }
    let u = parse_service_url(raw)
        .map_err(|e| format!("the service returned an unusable address: {e}"))?;
    if !u.host.eq_ignore_ascii_case(&service.host) {
        return Err(
            "the service pointed to a different host; refusing to send the key there".into(),
        );
    }
    Ok(u)
}

/// Sends `body` (an image of type `mime`) to the configured service and returns the smaller image.
pub fn shrink(ex: &External, body: &[u8], mime: &str) -> Result<Vec<u8>, String> {
    let key = resolve_key(ex);
    if key.is_none() && ex.auth != AuthStyle::None {
        return Err("no API key is set".into());
    }
    let key = key.unwrap_or_default();
    let service = parse_service_url(&ex.url)?;
    let timeout = Duration::from_secs(u64::from(ex.timeout_seconds));
    let mut headers = auth_headers(ex, &key);
    headers.push(("Content-Type".into(), mime.into()));
    let reply_cap = if ex.response == ResponseStyle::Binary {
        MAX_IMAGE_BYTES
    } else {
        MAX_JSON_BYTES
    };
    let first = request("POST", &service, &headers, body, timeout, reply_cap)?;
    if !(200..300).contains(&first.status) {
        return Err(explain(first.status));
    }
    let target = match ex.response {
        ResponseStyle::Binary => return Ok(first.body),
        ResponseStyle::Location => first
            .header("Location")
            .ok_or("the service did not return a result address")?
            .to_string(),
        ResponseStyle::JsonUrl => json_field(&first.body, &ex.json_path)
            .ok_or("the service reply has no result address at the configured field")?,
    };
    let target = result_url(&target, &service)?;
    let second = request(
        "GET",
        &target,
        &auth_headers(ex, &key),
        &[],
        timeout,
        MAX_IMAGE_BYTES,
    )?;
    if second.status != 200 {
        return Err(explain(second.status));
    }
    Ok(second.body)
}

/// "Test connection" in Settings: optimizes a small generated picture (this uses one service call).
pub fn test_connection(ex: &External) -> Result<String, String> {
    use image::ImageEncoder;
    let (w, h) = (96u32, 96u32);
    let px: Vec<u8> = (0..w * h)
        .flat_map(|i| [(i % w * 2) as u8, (i / w * 2) as u8, ((i * 7) % 251) as u8])
        .collect();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&px, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    let out = shrink(ex, &png, "image/png")?;
    Ok(format!(
        "works: {} bytes became {} bytes",
        png.len(),
        out.len()
    ))
}
