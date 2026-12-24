//! Reads a curl command, such as the ones that browsers copy.

use std::{collections::VecDeque, iter::Peekable, str::Chars};

use base64::{Engine as _, prelude::BASE64_STANDARD};

use crate::{
    json,
    model::{Auth, Body, KeyValue, Part, PartValue, Request},
    url::{encode_pairs, split_query},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub request: Request,
    /// What was left out, for showing it to the user.
    pub notes: Vec<String>,
}

pub fn is_curl(text: &str) -> bool {
    let text = text.trim_start().trim_start_matches("$ ").trim_start();
    let word = text.split_whitespace().next().unwrap_or_default();
    is_curl_program(word) && word.len() < text.len()
}

fn is_curl_program(word: &str) -> bool {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    !word.contains("://") && matches!(name.to_ascii_lowercase().as_str(), "curl" | "curl.exe")
}

/// Options without an effect on what is sent, or that askpad always does.
const SILENT: &[&str] = &[
    "compressed",
    "fail",
    "fail-with-body",
    "globoff",
    "http1.0",
    "http1.1",
    "http2",
    "http3",
    "http2-prior-knowledge",
    "include",
    "ipv4",
    "ipv6",
    "location",
    "location-trusted",
    "no-buffer",
    "no-progress-meter",
    "path-as-is",
    "progress-bar",
    "show-error",
    "silent",
    "tcp-nodelay",
    "verbose",
    "basic",
    "remote-name",
    "remote-header-name",
    "keepalive",
    "output",
    "write-out",
    "dump-header",
    "stderr",
    "trace",
    "trace-ascii",
    "connect-timeout",
    "retry",
    "retry-delay",
    "retry-max-time",
    "no-keepalive",
    "no-sessionid",
];

/// Options that are followed by a value.
const WITH_VALUE: &[&str] = &[
    "abstract-unix-socket",
    "alt-svc",
    "aws-sigv4",
    "cacert",
    "capath",
    "cert",
    "cert-type",
    "ciphers",
    "config",
    "connect-timeout",
    "connect-to",
    "continue-at",
    "cookie",
    "cookie-jar",
    "crlfile",
    "curves",
    "data",
    "data-ascii",
    "data-binary",
    "data-raw",
    "data-urlencode",
    "delegation",
    "dns-interface",
    "dns-ipv4-addr",
    "dns-ipv6-addr",
    "dns-servers",
    "doh-url",
    "dump-header",
    "egd-file",
    "engine",
    "etag-compare",
    "etag-save",
    "expect100-timeout",
    "form",
    "form-string",
    "happy-eyeballs-timeout-ms",
    "header",
    "hostpubmd5",
    "hostpubsha256",
    "hsts",
    "interface",
    "ip-tos",
    "json",
    "keepalive-cnt",
    "keepalive-time",
    "key",
    "key-type",
    "krb",
    "libcurl",
    "limit-rate",
    "local-port",
    "login-options",
    "max-filesize",
    "max-redirs",
    "max-time",
    "netrc-file",
    "noproxy",
    "oauth2-bearer",
    "output",
    "output-dir",
    "parallel-max",
    "pass",
    "pinnedpubkey",
    "preproxy",
    "proto",
    "proto-default",
    "proto-redir",
    "proxy",
    "proxy-cacert",
    "proxy-cert",
    "proxy-header",
    "proxy-key",
    "proxy-pass",
    "proxy-user",
    "proxy1.0",
    "pubkey",
    "random-file",
    "range",
    "rate",
    "referer",
    "request",
    "request-target",
    "resolve",
    "retry",
    "retry-delay",
    "retry-max-time",
    "sasl-authzid",
    "service-name",
    "socks4",
    "socks4a",
    "socks5",
    "socks5-hostname",
    "speed-limit",
    "speed-time",
    "stderr",
    "tls-max",
    "tls13-ciphers",
    "tlsauthtype",
    "tlspassword",
    "tlsuser",
    "trace",
    "trace-ascii",
    "unix-socket",
    "upload-file",
    "url",
    "url-query",
    "user",
    "user-agent",
    "variable",
    "write-out",
];

fn long_name(short: char) -> Option<&'static str> {
    Some(match short {
        'A' => "user-agent",
        'b' => "cookie",
        'c' => "cookie-jar",
        'C' => "continue-at",
        'd' => "data",
        'D' => "dump-header",
        'e' => "referer",
        'E' => "cert",
        'F' => "form",
        'f' => "fail",
        'g' => "globoff",
        'G' => "get",
        'H' => "header",
        'i' => "include",
        'I' => "head",
        'J' => "remote-header-name",
        'k' => "insecure",
        'K' => "config",
        'L' => "location",
        'm' => "max-time",
        'N' => "no-buffer",
        'o' => "output",
        'O' => "remote-name",
        'r' => "range",
        's' => "silent",
        'S' => "show-error",
        'T' => "upload-file",
        'u' => "user",
        'U' => "proxy-user",
        'v' => "verbose",
        'w' => "write-out",
        'x' => "proxy",
        'X' => "request",
        'y' => "speed-time",
        'Y' => "speed-limit",
        '#' => "progress-bar",
        '0' => "http1.0",
        '4' => "ipv4",
        '6' => "ipv6",
        _ => return None,
    })
}

pub fn parse(text: &str) -> Result<Imported, String> {
    let mut words: VecDeque<String> = split_words(text)?.into();
    if words.front().is_some_and(|word| word == "$") {
        words.pop_front();
    }
    if !words.pop_front().is_some_and(|word| is_curl_program(&word)) {
        return Err("This is not a curl command".into());
    }
    let mut command = Command::default();
    let mut only_urls = false;
    while let Some(word) = words.pop_front() {
        if only_urls || !word.starts_with('-') || word == "-" {
            command.add_url(word);
        } else if word == "--" {
            only_urls = true;
        } else if let Some(name) = word.strip_prefix("--") {
            let (name, value) = match name.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (name, None),
            };
            let value = if WITH_VALUE.contains(&name) {
                value.or_else(|| words.pop_front())
            } else {
                None
            };
            command.option(name, value);
        } else {
            let mut rest = word[1..].chars();
            while let Some(short) = rest.next() {
                let Some(name) = long_name(short) else {
                    command.note(format!("-{short}"));
                    continue;
                };
                if WITH_VALUE.contains(&name) {
                    let attached = rest.as_str().to_owned();
                    let value = if attached.is_empty() {
                        words.pop_front()
                    } else {
                        Some(attached)
                    };
                    command.option(name, value);
                    break;
                }
                command.option(name, None);
            }
        }
    }
    command.finish()
}

#[derive(Default)]
struct Command {
    urls: Vec<String>,
    method: Option<String>,
    headers: Vec<(String, String)>,
    /// Headers that curl would add on its own.
    without: Vec<String>,
    data: Vec<Data>,
    parts: Vec<Part>,
    upload: Option<String>,
    query: Vec<KeyValue>,
    auth: Auth,
    is_get: bool,
    is_head: bool,
    is_json: bool,
    insecure: bool,
    compressed: bool,
    timeout: u64,
    ignored: Vec<String>,
}

enum Data {
    Text(String),
    File(String),
}

impl Command {
    fn note(&mut self, option: String) {
        if !self.ignored.contains(&option) {
            self.ignored.push(option);
        }
    }

    fn add_url(&mut self, url: String) {
        self.urls.push(url);
    }

    fn option(&mut self, name: &str, value: Option<String>) {
        let value = value.unwrap_or_default();
        match name {
            "url" => self.add_url(value),
            "request" => self.method = Some(value),
            "header" => self.header(&value),
            "user-agent" => self.headers.push(("User-Agent".into(), value)),
            "referer" => self.headers.push(("Referer".into(), value)),
            // Without "=", it is the name of a file.
            "cookie" if value.contains('=') => self.headers.push(("Cookie".into(), value)),
            "oauth2-bearer" => self.auth = Auth::Bearer { token: value },
            "user" => {
                let (username, password) = value.split_once(':').unwrap_or((&value, ""));
                self.auth = Auth::Basic {
                    username: username.into(),
                    password: password.into(),
                };
            }
            "data" | "data-ascii" | "data-binary" | "json" => {
                self.is_json |= name == "json";
                self.data.push(match value.strip_prefix('@') {
                    Some(path) => Data::File(path.into()),
                    None => Data::Text(value),
                });
            }
            "data-raw" => self.data.push(Data::Text(value)),
            "data-urlencode" => self.data_urlencode(&value),
            "url-query" => {
                let (name, value) = value.split_once('=').unwrap_or((&value, ""));
                self.query.push(KeyValue::new(name, value));
            }
            "form" => self.form(&value),
            "form-string" => {
                let (name, value) = value.split_once('=').unwrap_or((&value, ""));
                self.parts.push(Part {
                    name: name.into(),
                    value: PartValue::Text(value.into()),
                    ..Part::default()
                });
            }
            "upload-file" => self.upload = Some(value),
            "get" => self.is_get = true,
            "head" => self.is_head = true,
            "insecure" => self.insecure = true,
            "max-time" => {
                self.timeout = value
                    .parse::<f64>()
                    .map_or(0, |seconds| seconds.ceil() as u64);
            }
            "compressed" => self.compressed = true,
            _ if SILENT.contains(&name) => {}
            _ => self.note(format!("--{name}")),
        }
    }

    fn header(&mut self, header: &str) {
        if header.starts_with('@') {
            self.note("--header with a file".into());
        } else if let Some((name, value)) = header.split_once(':') {
            let (name, value) = (name.trim(), value.trim());
            if value.is_empty() {
                self.without.push(name.to_lowercase());
            } else {
                self.headers.push((name.into(), value.into()));
            }
        } else if let Some(name) = header.trim_end().strip_suffix(';') {
            self.headers.push((name.trim().into(), String::new()));
        }
    }

    fn data_urlencode(&mut self, value: &str) {
        let encode = |text: &str| encode_pairs([("", text)])[1..].to_owned();
        let encoded = match value.find(['=', '@']) {
            Some(at) if value[at..].starts_with('@') => {
                self.note("--data-urlencode with a file".into());
                return;
            }
            Some(0) => encode(&value[1..]),
            // The name must already be encoded.
            Some(at) => format!("{}={}", &value[..at], encode(&value[at + 1..])),
            None => encode(value),
        };
        self.data.push(Data::Text(encoded));
    }

    /// Reads `name=value;type=text/plain`, where the value can be in quotes.
    fn form(&mut self, field: &str) {
        let (name, rest) = field.split_once('=').unwrap_or((field, ""));
        let (is_file, rest) = match rest.strip_prefix(['@', '<']) {
            Some(path) => (true, path),
            None => (false, rest),
        };
        let mut chars = rest.chars().peekable();
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' if chars.peek().is_some_and(|c| matches!(c, '"' | '\\')) => {
                        value.extend(chars.next());
                    }
                    c => value.push(c),
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| *c != ';') {
                value.push(c);
            }
        }
        let mut content_type = String::new();
        for attribute in chars.collect::<String>().split(';') {
            match attribute.trim().split_once('=') {
                Some(("type", kind)) => kind.trim_matches('"').clone_into(&mut content_type),
                Some((other, _)) => self.note(format!("--form with {other}")),
                None => {}
            }
        }
        self.parts.push(Part {
            name: name.into(),
            value: if is_file {
                PartValue::File(value)
            } else {
                PartValue::Text(value)
            },
            content_type,
            enabled: true,
        });
    }

    fn finish(mut self) -> Result<Imported, String> {
        // The value of an unknown option can look like a second URL.
        let position = self.urls.iter().position(|url| looks_like_url(url));
        let url = match position {
            Some(position) => self.urls.swap_remove(position),
            None => self.urls.pop().ok_or("The curl command has no URL")?,
        };
        if self.urls.iter().any(|url| looks_like_url(url)) {
            self.note("more than one URL".into());
        }
        let (mut url, mut params) = split_query(&url);
        url.truncate(url.find('#').unwrap_or(url.len()));
        if !url.contains("://") && !url.starts_with("{{") {
            url.insert_str(0, "http://");
        }
        params.append(&mut self.query);
        if self.is_get {
            for data in std::mem::take(&mut self.data) {
                if let Data::Text(text) = data {
                    params.extend(split_query(&format!("?{text}")).1);
                }
            }
        }

        let has_body = !self.data.is_empty() || !self.parts.is_empty();
        let method = match self.method.take() {
            Some(method) => method,
            None if self.is_head => "HEAD".into(),
            None if self.upload.is_some() => "PUT".into(),
            None if has_body => "POST".into(),
            None => "GET".into(),
        };
        let body = self.body();
        self.auth_from_header();
        if self.compressed {
            // The browser accepts more than askpad can read. The server chooses without it.
            self.headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case("accept-encoding"));
        }

        let mut request = Request {
            name: name_of(&url),
            method,
            url,
            params,
            headers: self
                .headers
                .into_iter()
                .map(|(name, value)| KeyValue::new(name, value))
                .collect(),
            // Without auth in the command, the collection must not add any.
            auth: self.auth,
            body,
            ..Request::default()
        };
        // Redirects are followed even without `-L`, as in the browser the command came from.
        request.options.verify_certificates = !self.insecure;
        request.options.timeout_seconds = self.timeout;
        let notes = if self.ignored.is_empty() {
            Vec::new()
        } else {
            vec![format!("Left out: {}", self.ignored.join(", "))]
        };
        Ok(Imported { request, notes })
    }

    fn take_header(&mut self, name: &str) -> Option<String> {
        let index = self
            .headers
            .iter()
            .position(|(header, _)| header.eq_ignore_ascii_case(name))?;
        Some(self.headers.remove(index).1)
    }

    fn body(&mut self) -> Body {
        if !self.parts.is_empty() {
            return Body::Multipart {
                parts: std::mem::take(&mut self.parts),
            };
        }
        if self.data.is_empty() && self.upload.is_none() {
            return Body::None;
        }
        if self.is_json
            && !self
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case("accept"))
        {
            self.headers
                .push(("Accept".into(), "application/json".into()));
        }
        let default = match (&self.upload, self.is_json) {
            (Some(_), _) => "",
            (None, true) => "application/json",
            (None, false) => "application/x-www-form-urlencoded",
        };
        let content_type = match self.take_header("content-type") {
            Some(content_type) => content_type,
            None if self.without.iter().any(|name| name == "content-type") => String::new(),
            None => default.into(),
        };

        if let Some(path) = self.upload.take() {
            return Body::File { path, content_type };
        }
        if let [Data::File(path)] = self.data.as_slice() {
            return Body::File {
                path: path.clone(),
                content_type,
            };
        }
        let mut texts = Vec::new();
        for data in std::mem::take(&mut self.data) {
            match data {
                Data::Text(text) => texts.push(text),
                Data::File(path) => self.note(format!("the file {path}")),
            }
        }
        let text = texts.join(if self.is_json { "" } else { "&" });

        match content_type.to_ascii_lowercase().as_str() {
            "application/json" => Body::Json {
                text: if text.contains('\n') {
                    text
                } else {
                    json::format(&text).unwrap_or(text)
                },
            },
            "application/x-www-form-urlencoded" if is_form(&text) => Body::Form {
                fields: split_query(&format!("?{text}")).1,
            },
            _ => Body::Text { text, content_type },
        }
    }

    fn auth_from_header(&mut self) {
        if self.auth != Auth::Inherit {
            return;
        }
        self.auth = Auth::None;
        let Some(value) = self.take_header("authorization") else {
            return;
        };
        let (scheme, rest) = value.split_once(' ').unwrap_or((&value, ""));
        if scheme.eq_ignore_ascii_case("bearer") && !rest.trim().is_empty() {
            self.auth = Auth::Bearer {
                token: rest.trim().into(),
            };
            return;
        }
        let decoded = BASE64_STANDARD
            .decode(rest.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        if scheme.eq_ignore_ascii_case("basic")
            && let Some((username, password)) = decoded.as_deref().and_then(|t| t.split_once(':'))
        {
            self.auth = Auth::Basic {
                username: username.into(),
                password: password.into(),
            };
            return;
        }
        self.headers.push(("Authorization".into(), value));
    }
}

fn looks_like_url(text: &str) -> bool {
    text.contains("://")
        || text.starts_with("localhost")
        || text.starts_with("{{")
        || text
            .split(['/', '?', ':'])
            .next()
            .is_some_and(|host| host.contains('.'))
}

/// Whether the text is the same after it was split into fields and joined again.
fn is_form(text: &str) -> bool {
    text.contains('=')
        && !text.contains(['\n', '{', '<', '"'])
        && text
            .split('&')
            .all(|pair| pair.contains('=') && !pair.starts_with('='))
        && split_query(&format!("?{text}"))
            .1
            .iter()
            .all(|field| !field.name.contains('\u{FFFD}'))
}

/// A short name for a request, taken from the end of its URL.
pub fn name_of(url: &str) -> String {
    let address = url.split_once("://").map_or(url, |(_, rest)| rest);
    let mut segments = address.split('/').filter(|segment| !segment.is_empty());
    let name = segments.next_back().unwrap_or("New request");
    percent_encoding::percent_decode_str(name)
        .decode_utf8_lossy()
        .into_owned()
}

/// Splits a command like a shell. Stops where a second command starts.
fn split_words(text: &str) -> Result<Vec<String>, String> {
    let unescaped;
    let text = if text.contains("^\"") {
        unescaped = without_carets(text);
        &unescaped
    } else {
        text
    };
    let mut words = Vec::new();
    // Escapes can describe single bytes of a character.
    let mut word: Option<Vec<u8>> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some('\r') => {
                    chars.next_if_eq(&'\n');
                }
                Some(c) => push(word.get_or_insert_default(), c),
            },
            '\'' => single_quoted(&mut chars, word.get_or_insert_default())?,
            '"' => double_quoted(&mut chars, word.get_or_insert_default())?,
            '$' if chars.next_if_eq(&'\'').is_some() => {
                ansi_quoted(&mut chars, word.get_or_insert_default())?;
            }
            '|' | ';' | '&' | '>' | '\n' => break,
            '#' if word.is_none() => break,
            c if c.is_whitespace() => words.extend(word.take()),
            c => push(word.get_or_insert_default(), c),
        }
    }
    words.extend(word);
    Ok(words
        .into_iter()
        .map(|word| String::from_utf8_lossy(&word).into_owned())
        .collect())
}

fn push(word: &mut Vec<u8>, c: char) {
    word.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

const OPEN_QUOTE: &str = "The command has a quote that is not closed";

fn single_quoted(chars: &mut Peekable<Chars>, word: &mut Vec<u8>) -> Result<(), String> {
    loop {
        match chars.next().ok_or(OPEN_QUOTE)? {
            '\'' => return Ok(()),
            c => push(word, c),
        }
    }
}

fn double_quoted(chars: &mut Peekable<Chars>, word: &mut Vec<u8>) -> Result<(), String> {
    loop {
        match chars.next().ok_or(OPEN_QUOTE)? {
            '"' => return Ok(()),
            '\\' => match chars.next().ok_or(OPEN_QUOTE)? {
                '\n' => {}
                c @ ('"' | '\\' | '$' | '`') => push(word, c),
                c => {
                    push(word, '\\');
                    push(word, c);
                }
            },
            c => push(word, c),
        }
    }
}

/// Reads `$'…'`, which Chrome and Firefox use for text with special characters.
fn ansi_quoted(chars: &mut Peekable<Chars>, word: &mut Vec<u8>) -> Result<(), String> {
    fn number(chars: &mut Peekable<Chars>, radix: u32, max: usize) -> Option<u32> {
        let mut digits = String::new();
        while digits.len() < max
            && let Some(c) = chars.next_if(|c| c.is_digit(radix))
        {
            digits.push(c);
        }
        u32::from_str_radix(&digits, radix).ok()
    }
    loop {
        match chars.next().ok_or(OPEN_QUOTE)? {
            '\'' => return Ok(()),
            '\\' => match chars.next().ok_or(OPEN_QUOTE)? {
                'n' => word.push(b'\n'),
                'r' => word.push(b'\r'),
                't' => word.push(b'\t'),
                'a' => word.push(7),
                'b' => word.push(8),
                'e' | 'E' => word.push(27),
                'f' => word.push(12),
                'v' => word.push(11),
                c @ ('\\' | '\'' | '"' | '?') => push(word, c),
                'x' => word.extend(number(chars, 16, 2).and_then(|n| u8::try_from(n).ok())),
                kind @ ('u' | 'U') => {
                    let max = if kind == 'u' { 4 } else { 8 };
                    let mut code = number(chars, 16, max).unwrap_or(0xFFFD);
                    // Browsers write characters above U+FFFF as two halves.
                    if (0xD800..0xDC00).contains(&code) {
                        let mut ahead = chars.clone();
                        if ahead.next() == Some('\\')
                            && ahead.next() == Some('u')
                            && let Some(low @ 0xDC00..0xE000) = number(&mut ahead, 16, 4)
                        {
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            *chars = ahead;
                        }
                    }
                    push(word, char::from_u32(code).unwrap_or('\u{FFFD}'));
                }
                c @ '0'..='7' => {
                    let mut value = c.to_digit(8).unwrap_or(0);
                    for _ in 0..2 {
                        if let Some(c) = chars.next_if(|c| c.is_digit(8)) {
                            value = value * 8 + c.to_digit(8).unwrap_or(0);
                        }
                    }
                    word.push((value & 0xFF) as u8);
                }
                c => {
                    push(word, '\\');
                    push(word, c);
                }
            },
            c => push(word, c),
        }
    }
}

/// Undoes the escapes of the Windows command prompt ("Copy as cURL (cmd)").
fn without_carets(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '^' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\r') => {
                chars.next_if_eq(&'\n');
                // Inside a text, a line break is written as two of them.
                if chars.next_if_eq(&'\r').is_some() | chars.next_if_eq(&'\n').is_some() {
                    out.push('\n');
                    chars.next_if_eq(&'\n');
                }
            }
            Some('\n') => {
                if chars.next_if_eq(&'\n').is_some() {
                    out.push('\n');
                }
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        codegen::{Language, generate},
        prepare::prepare,
    };

    fn request(text: &str) -> Request {
        let imported = parse(text).unwrap();
        assert_eq!(imported.notes, [""; 0], "{text}");
        imported.request
    }

    #[test]
    fn splits_words_like_a_shell() {
        for (text, expected) in [
            ("a  b\tc", vec!["a", "b", "c"]),
            ("a 'b c' \"d $e\" f\\ g", vec!["a", "b c", "d $e", "f g"]),
            ("a'b'\"c\"d ''", vec!["abcd", ""]),
            (r#""a\"b\\c\d""#, vec![r#"a"b\c\d"#]),
            ("a \\\n  b \\\r\n c\nd", vec!["a", "b", "c"]),
            (r"$'a\'b\n\x41\u00e7\303\247\!'", vec!["a'b\nAçç\\!"]),
            (r"$'\ud83d\ude00 \U0001F600'", vec!["😀 😀"]),
            ("a | jq .", vec!["a"]),
            ("a 'x|y;z' # comment", vec!["a", "x|y;z"]),
        ] {
            assert_eq!(split_words(text).unwrap(), expected, "{text}");
        }
        assert!(split_words("a 'b").is_err());
        assert!(split_words("a \"b").is_err());
    }

    #[test]
    fn recognizes_commands() {
        for text in [
            "curl a.io",
            "  $ curl a.io",
            "/usr/bin/curl -X GET a",
            "curl.exe\n a",
        ] {
            assert!(is_curl(text), "{text}");
        }
        for text in ["curl", "https://a.io/curl x", "curly a", ""] {
            assert!(!is_curl(text), "{text}");
        }
        assert!(parse("wget a.io").is_err());
        assert!(parse("curl -v").is_err());
    }

    #[test]
    fn reads_a_command_from_chrome() {
        let request = request(
            r#"curl 'https://api.a.io/v1/users?page=2&q=a%20b' \
  -H 'accept: application/json' \
  -H 'authorization: Bearer abc.def' \
  -H 'content-type: application/json' \
  -b 'sid=1; theme=dark' \
  -H 'user-agent: Mozilla/5.0 (X11; Linux x86_64)' \
  --data-raw $'{"name":"O\'Neil","emoji":"\ud83d\ude00","text":"a\\nb"}'"#,
        );
        assert_eq!(request.method, "POST");
        assert_eq!(request.name, "users");
        assert_eq!(request.url, "https://api.a.io/v1/users");
        assert_eq!(
            request.params,
            [KeyValue::new("page", "2"), KeyValue::new("q", "a b")]
        );
        assert_eq!(
            request.auth,
            Auth::Bearer {
                token: "abc.def".into()
            }
        );
        let names: Vec<_> = request.headers.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["accept", "Cookie", "user-agent"]);
        let Body::Json { text } = &request.body else {
            panic!("{:?}", request.body)
        };
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["name"], "O'Neil");
        assert_eq!(value["emoji"], "😀");
        assert_eq!(value["text"], "a\nb");
    }

    #[test]
    fn reads_a_command_from_firefox() {
        let request = request(
            "curl 'https://a.io/login' --compressed -X POST \
             -H 'Accept-Encoding: gzip, deflate, br, zstd' \
             -H 'Content-Type: application/x-www-form-urlencoded' \
             --data-raw 'user=me&password=a%26b+c'",
        );
        assert_eq!(request.headers, []);
        assert_eq!(
            request.body,
            Body::Form {
                fields: vec![
                    KeyValue::new("user", "me"),
                    KeyValue::new("password", "a&b c")
                ]
            }
        );
    }

    #[test]
    fn reads_a_command_for_the_windows_prompt() {
        let request = request(
            "curl ^\"https://a.io/x?a=1^&b=2^\" ^\n  -H ^\"accept: */*^\" ^\n  \
             --data-raw ^\"^{^\\^\"a^\\^\":1^}^\" -H ^\"content-type: application/json^\"",
        );
        assert_eq!(request.params.len(), 2);
        assert_eq!(
            request.body,
            Body::Json {
                text: "{\n  \"a\": 1\n}".into()
            }
        );
    }

    #[test]
    fn understands_the_options() {
        let headers = |text: &str| request(text).headers;
        assert_eq!(request("curl a.io -XPUT").method, "PUT");
        assert_eq!(request("curl -sSLX DELETE a.io").method, "DELETE");
        assert_eq!(request("curl -I a.io").method, "HEAD");
        assert_eq!(request("curl a.io").url, "http://a.io");
        assert_eq!(request("curl -d @x.bin a.io").method, "POST");
        assert_eq!(request("curl -T x.bin a.io").method, "PUT");
        assert_eq!(
            headers("curl a.io -H 'X-A;' -H 'Accept:'"),
            [KeyValue::new("X-A", "")]
        );
        assert_eq!(
            headers("curl a.io -Aagent"),
            [KeyValue::new("User-Agent", "agent")]
        );
        let get = request("curl -G -d a=1 --data-urlencode 'b=x y' 'a.io?c=3'");
        assert_eq!(get.method, "GET");
        assert_eq!(get.params.len(), 3);
        assert_eq!(get.params[2], KeyValue::new("b", "x y"));
        let options = request("curl -k -m 2.5 a.io").options;
        assert!(!options.verify_certificates && options.timeout_seconds == 3);
        assert_eq!(
            request("curl a.io -H 'Authorization: Basic bWU6cHc='").auth,
            request("curl a.io -u me:pw").auth
        );
        // Data without a type is a form for curl, even if it is JSON.
        assert_eq!(
            request("curl a.io -d '{\"a\":1}'").body,
            Body::Text {
                text: "{\"a\":1}".into(),
                content_type: "application/x-www-form-urlencoded".into()
            }
        );
        assert!(matches!(
            request("curl a.io --json '{}'").body,
            Body::Json { .. }
        ));
    }

    #[test]
    fn reports_what_is_left_out() {
        let imported =
            parse("curl --proxy http://p.io:1 --unknown -Z https://a.io/x -o out").unwrap();
        assert_eq!(imported.request.url, "https://a.io/x");
        assert_eq!(imported.notes, ["Left out: --proxy, --unknown, -Z"]);
        let imported = parse("curl --strange value https://a.io").unwrap();
        assert_eq!(imported.request.url, "https://a.io");
    }

    #[test]
    fn reads_what_the_code_export_writes() {
        let part = |name: &str, value, content_type: &str| Part {
            name: name.into(),
            value,
            content_type: content_type.into(),
            enabled: true,
        };
        let bodies = [
            Body::None,
            Body::Json {
                text: "{\n  \"a\": \"it's \\\"x\\\" \\\\ $y\"\n}".into(),
            },
            Body::Text {
                text: "one\ntwo 'x'".into(),
                content_type: String::new(),
            },
            Body::Text {
                text: "<a/>".into(),
                content_type: "text/xml; charset=utf-8".into(),
            },
            Body::Form {
                fields: vec![KeyValue::new("a b", "c&d=e"), KeyValue::new("ç", "+")],
            },
            Body::Multipart {
                parts: vec![
                    part("a", PartValue::Text("@x;\"y\"".into()), ""),
                    part(
                        "b",
                        PartValue::Text("{\"c\": \"\\\\;\"}".into()),
                        "application/json",
                    ),
                    part(
                        "f",
                        PartValue::File("/tmp/a;b \"c\".txt".into()),
                        "text/csv",
                    ),
                ],
            },
            Body::File {
                path: "/tmp/it's".into(),
                content_type: "image/png".into(),
            },
        ];
        for body in bodies {
            let original = Request {
                name: "x".into(),
                method: "PATCH".into(),
                url: "https://a.io/x".into(),
                params: vec![KeyValue::new("q", "a b&c")],
                headers: vec![KeyValue::new("X-A", "it's"), KeyValue::new("X-Empty", "")],
                auth: Auth::Basic {
                    username: "me".into(),
                    password: "a:b".into(),
                },
                body,
                ..Request::default()
            };
            let command = generate(Language::Curl, &prepare(&original).unwrap());
            assert_eq!(request(&command), original, "{command}");
        }
    }
}
