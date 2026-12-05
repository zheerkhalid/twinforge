//! HTTPS downloads through WinHTTP, the web client that is part of Windows.
//!
//! Used only for the optional AI matching files, and only when the user asks
//! for them in Settings. Nothing else in TwinForge goes online.

/// What the server answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub status: u32,
    /// The size of the whole file, when the server said it (from
    /// `Content-Range` for a part, else `Content-Length`).
    pub total: Option<u64>,
}

/// The total size in a `Content-Range` value such as `bytes 0-99/1234`.
pub fn range_total(value: &str) -> Option<u64> {
    value.rsplit('/').next()?.trim().parse().ok()
}

/// Splits `https://host/path` into host and path.
pub fn split_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("only https addresses are used: {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains(['@', ' ']) {
        return Err(format!("not a web address: {url}"));
    }
    Ok((host.to_string(), path.to_string()))
}

/// Downloads `url` (optionally only `range`, an HTTP range such as
/// `bytes=0-99` or `bytes=-4096`), handing every piece to `sink`. `sink`
/// returns false to stop early (cancel). Redirects are followed.
#[cfg(windows)]
pub fn get(
    url: &str,
    range: Option<&str>,
    sink: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<Answer, String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle WinHTTP gave us, closed once.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    let failed = |what: &str| {
        format!(
            "the download failed ({what}): {}",
            std::io::Error::last_os_error()
        )
    };
    let (host, path) = split_url(url)?;
    let (host_w, path_w) = (wide(&host), wide(&path));
    // SAFETY: WinHTTP calls with buffers that outlive each call; every
    // handle is closed by `Handle` in reverse order of opening.
    unsafe {
        let session = Handle(WinHttpOpen(
            w!("TwinForge"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(failed("open"));
        }
        let _ = WinHttpSetTimeouts(session.0, 20_000, 20_000, 30_000, 60_000);
        let connect = Handle(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), 443, 0));
        if connect.0.is_null() {
            return Err(failed("connect"));
        }
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if request.0.is_null() {
            return Err(failed("request"));
        }
        if let Some(r) = range {
            let header: Vec<u16> = format!("Range: {r}").encode_utf16().collect();
            WinHttpAddRequestHeaders(request.0, &header, WINHTTP_ADDREQ_FLAG_ADD)
                .map_err(|_| failed("range"))?;
        }
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| failed("send"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| failed("answer"))?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|_| failed("status"))?;
        let text_header = |level: u32| -> Option<String> {
            let mut buf = vec![0u16; 256];
            let mut bytes = (buf.len() * 2) as u32;
            WinHttpQueryHeaders(
                request.0,
                level,
                PCWSTR::null(),
                Some(buf.as_mut_ptr() as *mut _),
                &mut bytes,
                std::ptr::null_mut(),
            )
            .ok()?;
            Some(String::from_utf16_lossy(&buf[..bytes as usize / 2]))
        };
        let total = text_header(WINHTTP_QUERY_CONTENT_RANGE)
            .and_then(|v| range_total(&v))
            .or_else(|| {
                text_header(WINHTTP_QUERY_CONTENT_LENGTH).and_then(|v| v.trim().parse().ok())
            });
        let answer = Answer { status, total };
        if status != 200 && status != 206 {
            return Ok(answer);
        }
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let mut got = 0u32;
            WinHttpReadData(
                request.0,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut got,
            )
            .map_err(|_| failed("read"))?;
            if got == 0 {
                break;
            }
            if !sink(&buf[..got as usize]) {
                break;
            }
        }
        Ok(answer)
    }
}

#[cfg(not(windows))]
pub fn get(_: &str, _: Option<&str>, _: &mut dyn FnMut(&[u8]) -> bool) -> Result<Answer, String> {
    Err("downloads need Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_ranges() {
        assert_eq!(
            split_url("https://huggingface.co/a/b?x=1").unwrap(),
            ("huggingface.co".to_string(), "/a/b?x=1".to_string())
        );
        assert_eq!(split_url("https://example.org").unwrap().1, "/");
        assert!(split_url("http://example.org/x").is_err());
        assert!(split_url("https://user@host/x").is_err());
        assert_eq!(range_total("bytes 0-99/1234"), Some(1234));
        assert_eq!(range_total("bytes */1234"), Some(1234));
        assert_eq!(range_total("bytes 0-99/*"), None);
    }
}
