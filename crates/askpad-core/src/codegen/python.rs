use super::{Code, file_name, quoted};
use crate::prepare::{PreparedBody, PreparedPart, PreparedPartValue, PreparedRequest};

pub fn generate(request: &PreparedRequest) -> String {
    let mut code = Code::default();
    code.line("import requests\n");
    code.line("response = requests.request(");
    let mut argument = |text: String| code.line(format!("    {text},"));
    argument(quoted(&request.method));
    argument(quoted(request.url.as_str()));

    let mut headers: Vec<(String, String)> = Vec::new();
    for (name, value) in request.plain_headers() {
        // A dictionary holds each name once.
        match headers
            .iter_mut()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            Some((_, existing)) => {
                existing.push_str(", ");
                existing.push_str(value);
            }
            None => headers.push((name.to_owned(), value.to_owned())),
        }
    }
    if !headers.is_empty() {
        let rows: Vec<_> = headers
            .iter()
            .map(|(name, value)| format!("        {}: {},\n", quoted(name), quoted(value)))
            .collect();
        argument(format!("headers={{\n{}    }}", rows.concat()));
    }
    if let Some((user, password)) = &request.basic_auth {
        argument(format!("auth=({}, {})", quoted(user), quoted(password)));
    }
    match &request.body {
        PreparedBody::Empty => {}
        PreparedBody::Text(text) => {
            argument(format!("data={}.encode()", text_literal(text)));
        }
        PreparedBody::File(path) => argument(format!("data={}", open(path))),
        PreparedBody::Multipart(parts) => {
            let rows: Vec<_> = parts
                .iter()
                .map(|value| format!("        {},\n", part(value)))
                .collect();
            argument(format!("files=[\n{}    ]", rows.concat()));
        }
    }
    if !request.options.follow_redirects {
        argument("allow_redirects=False".into());
    }
    if !request.options.verify_certificates {
        argument("verify=False".into());
    }
    if request.options.timeout_seconds > 0 {
        argument(format!("timeout={}", request.options.timeout_seconds));
    }
    code.line(")");
    code.line("print(response.status_code, response.text)");
    code.0
}

fn open(path: &std::path::Path) -> String {
    format!("open({}, \"rb\")", quoted(&path.display().to_string()))
}

fn part(part: &PreparedPart) -> String {
    let (file, value) = match &part.value {
        PreparedPartValue::Text(text) => ("None".to_owned(), quoted(text)),
        PreparedPartValue::File(path) => (quoted(&file_name(path)), open(path)),
    };
    let content_type = part
        .content_type
        .as_ref()
        .map_or_else(String::new, |kind| format!(", {}", quoted(kind)));
    format!("({}, ({file}, {value}{content_type}))", quoted(&part.name))
}

/// Keeps the line breaks of longer texts readable.
fn text_literal(text: &str) -> String {
    if !text.contains('\n')
        || text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return quoted(text);
    }
    let mut escaped = text.replace('\\', r"\\").replace("\"\"\"", "\\\"\\\"\\\"");
    if escaped.ends_with('"') {
        escaped.pop();
        escaped.push_str("\\\"");
    }
    format!("\"\"\"{escaped}\"\"\"")
}
