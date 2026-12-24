use crate::prepare::{PreparedBody, PreparedPart, PreparedPartValue, PreparedRequest};

pub fn generate(request: &PreparedRequest) -> String {
    let mut arguments = Vec::new();
    let url = request.url.as_str();

    let default_method = if request.has_body() { "POST" } else { "GET" };
    if request.method == "HEAD" {
        arguments.push("--head".to_owned());
    } else if request.method != default_method {
        arguments.push(format!("-X {}", word(&request.method)));
    }
    if request.options.follow_redirects {
        arguments.push("-L".to_owned());
    }
    // curl gives these characters a meaning of their own.
    if url.contains(['[', ']', '{', '}']) {
        arguments.push("-g".to_owned());
    }
    let first = arguments.join(" ");
    let mut lines = vec![if first.is_empty() {
        quoted(url)
    } else {
        format!("{first} {}", quoted(url))
    }];

    if !request.options.verify_certificates {
        lines.push("-k".to_owned());
    }
    if request.options.timeout_seconds > 0 {
        lines.push(format!("--max-time {}", request.options.timeout_seconds));
    }
    if let Some((user, password)) = &request.basic_auth {
        lines.push(format!("-u {}", quoted(&format!("{user}:{password}"))));
    }
    for (name, value) in request.plain_headers() {
        // With a colon, curl would remove the header.
        let header = if value.is_empty() {
            format!("{name};")
        } else {
            format!("{name}: {value}")
        };
        lines.push(format!("-H {}", quoted(&header)));
    }
    let sends_type = matches!(request.body, PreparedBody::Text(_) | PreparedBody::File(_));
    if sends_type && request.header("content-type").is_none() {
        lines.push("-H 'Content-Type:'".to_owned());
    }
    match &request.body {
        PreparedBody::Empty => {}
        PreparedBody::Text(text) => lines.push(format!("--data-raw {}", quoted(text))),
        PreparedBody::File(path) => {
            let path = format!("@{}", path.display());
            lines.push(format!("--data-binary {}", quoted(&path)));
        }
        PreparedBody::Multipart(parts) => lines.extend(parts.iter().map(part)),
    }
    format!("curl {}\n", lines.join(" \\\n  "))
}

fn part(part: &PreparedPart) -> String {
    let content_type = part
        .content_type
        .as_ref()
        .map_or_else(String::new, |content_type| format!(";type={content_type}"));
    match &part.value {
        PreparedPartValue::Text(text) if content_type.is_empty() => {
            format!("--form-string {}", quoted(&format!("{}={text}", part.name)))
        }
        PreparedPartValue::Text(text) => {
            let field = format!("{}={}{content_type}", part.name, form_quoted(text));
            format!("-F {}", quoted(&field))
        }
        PreparedPartValue::File(path) => {
            let path = path.display().to_string();
            let field = format!("{}=@{}{content_type}", part.name, form_quoted(&path));
            format!("-F {}", quoted(&field))
        }
    }
}

/// Quotes for the shell.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn word(text: &str) -> String {
    if text.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        text.to_owned()
    } else {
        quoted(text)
    }
}

/// Quotes for the value of `-F`, where `;` and `@` have a meaning.
fn form_quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""))
}
