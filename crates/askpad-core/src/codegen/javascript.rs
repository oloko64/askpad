use super::{Code, file_name, quoted};
use crate::prepare::{PreparedBody, PreparedPart, PreparedPartValue, PreparedRequest};

pub fn generate(request: &PreparedRequest) -> String {
    let mut code = Code::default();
    let uses_files = match &request.body {
        PreparedBody::File(_) => true,
        PreparedBody::Multipart(parts) => parts
            .iter()
            .any(|part| matches!(part.value, PreparedPartValue::File(_))),
        _ => false,
    };
    if uses_files {
        code.line("import { openAsBlob } from \"node:fs\";\n");
    }
    if !request.options.verify_certificates {
        code.line(
            "// fetch always checks certificates. In Node.js, set NODE_TLS_REJECT_UNAUTHORIZED=0.",
        );
    }
    if request.has_body() && matches!(request.method.as_str(), "GET" | "HEAD") {
        code.line("// fetch does not allow a body for GET and HEAD.");
    }
    if let PreparedBody::Multipart(parts) = &request.body {
        let is_typed_text = |part: &PreparedPart| {
            part.content_type.is_some() && matches!(part.value, PreparedPartValue::Text(_))
        };
        if parts.iter().any(is_typed_text) {
            code.line("// FormData sends a Blob with a file name, unlike askpad.");
        }
        code.line("const form = new FormData();");
        for part in parts {
            let name = quoted(&part.name);
            let options = part
                .content_type
                .as_ref()
                .map(|kind| format!("{{ type: {} }}", quoted(kind)));
            code.line(match (&part.value, options) {
                (PreparedPartValue::Text(text), None) => {
                    format!("form.append({name}, {});", quoted(text))
                }
                (PreparedPartValue::Text(text), Some(options)) => {
                    format!(
                        "form.append({name}, new Blob([{}], {options}));",
                        quoted(text)
                    )
                }
                (PreparedPartValue::File(path), options) => {
                    let options =
                        options.map_or_else(String::new, |options| format!(", {options}"));
                    let file = file_name(path);
                    let path = quoted(&path.display().to_string());
                    format!(
                        "form.append({name}, await openAsBlob({path}{options}), {});",
                        quoted(&file)
                    )
                }
            });
        }
        code.line("");
    }

    let url = quoted(request.url.as_str());
    let options = options(request);
    if options.is_empty() {
        code.line(format!("const response = await fetch({url});"));
    } else {
        code.line(format!("const response = await fetch({url}, {{"));
        for option in options {
            code.line(format!("  {option},"));
        }
        code.line("});");
    }
    code.line("console.log(response.status, await response.text());");
    code.0
}

fn options(request: &PreparedRequest) -> Vec<String> {
    let mut options = Vec::new();
    if request.method != "GET" {
        options.push(format!("method: {}", quoted(&request.method)));
    }
    let mut headers: Vec<_> = request
        .plain_headers()
        .map(|(name, value)| (quoted(name), quoted(value)))
        .collect();
    if let Some((user, password)) = &request.basic_auth {
        let credentials = quoted(&format!("{user}:{password}"));
        let value = format!("\"Basic \" + btoa({credentials})");
        headers.push((quoted("Authorization"), value));
    }
    if !headers.is_empty() {
        let (open, close, rows): (_, _, Vec<_>) = if request.has_repeated_headers() {
            let rows = headers.iter().map(|(n, v)| format!("    [{n}, {v}],\n"));
            ('[', ']', rows.collect())
        } else {
            let rows = headers.iter().map(|(n, v)| format!("    {n}: {v},\n"));
            ('{', '}', rows.collect())
        };
        options.push(format!("headers: {open}\n{}  {close}", rows.concat()));
    }
    match &request.body {
        PreparedBody::Empty => {}
        PreparedBody::Text(text) => options.push(format!("body: {}", text_literal(text))),
        PreparedBody::Multipart(_) => options.push("body: form".into()),
        PreparedBody::File(path) => {
            let path = quoted(&path.display().to_string());
            options.push(format!("body: await openAsBlob({path})"));
        }
    }
    if !request.options.follow_redirects {
        options.push("redirect: \"manual\"".into());
    }
    if request.options.timeout_seconds > 0 {
        let millis = request.options.timeout_seconds * 1000;
        options.push(format!("signal: AbortSignal.timeout({millis})"));
    }
    options
}

/// Keeps the line breaks of longer texts readable.
fn text_literal(text: &str) -> String {
    // A template literal would turn "\r\n" into "\n".
    if !text.contains('\n') || text.contains('\r') {
        return quoted(text);
    }
    let escaped = text
        .replace('\\', r"\\")
        .replace('`', r"\`")
        .replace("${", r"\${");
    format!("`{escaped}`")
}
