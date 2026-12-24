use super::{Code, file_name};
use crate::prepare::{PreparedBody, PreparedPart, PreparedPartValue, PreparedRequest};

pub fn generate(request: &PreparedRequest) -> String {
    let mut code = Code::default();
    let features = if matches!(request.body, PreparedBody::Multipart(_)) {
        ", features = [\"multipart\"]"
    } else {
        ""
    };
    code.line("// [dependencies]");
    if features.is_empty() {
        code.line("// reqwest = \"0.13\"");
    } else {
        code.line(format!("// reqwest = {{ version = \"0.13\"{features} }}"));
    }
    code.line("// tokio = { version = \"1\", features = [\"full\"] }\n");
    code.line("#[tokio::main]");
    code.line("async fn main() -> Result<(), Box<dyn std::error::Error>> {");
    client(&mut code, request);
    if let PreparedBody::Multipart(parts) = &request.body {
        code.line("    let form = reqwest::multipart::Form::new()");
        for (index, value) in parts.iter().enumerate() {
            let end = if index + 1 == parts.len() { ";" } else { "" };
            code.line(format!("        {}{end}", part(value)));
        }
    }

    code.line("    let response = client");
    let url = literal(request.url.as_str());
    code.line(match request.method.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" => {
            format!("        .{}({url})", request.method.to_lowercase())
        }
        method => format!(
            "        .request(reqwest::Method::from_bytes(b{})?, {url})",
            literal(method)
        ),
    });
    for (name, value) in request.plain_headers() {
        code.line(format!(
            "        .header({}, {})",
            literal(name),
            literal(value)
        ));
    }
    if let Some((user, password)) = &request.basic_auth {
        code.line(format!(
            "        .basic_auth({}, Some({}))",
            literal(user),
            literal(password)
        ));
    }
    match &request.body {
        PreparedBody::Empty => {}
        PreparedBody::Text(text) => code.line(format!("        .body({})", literal(text))),
        PreparedBody::Multipart(_) => code.line("        .multipart(form)"),
        PreparedBody::File(path) => {
            code.line(format!("        .body({})", read(path)));
        }
    }
    code.line("        .send()");
    code.line("        .await?;");
    code.line("    println!(\"{}\", response.status());");
    code.line("    println!(\"{}\", response.text().await?);");
    code.line("    Ok(())");
    code.line("}");
    code.0
}

fn client(code: &mut Code, request: &PreparedRequest) {
    let options = &request.options;
    let mut settings = Vec::new();
    if !options.follow_redirects {
        settings.push(".redirect(reqwest::redirect::Policy::none())".to_owned());
    }
    if !options.verify_certificates {
        settings.push(".danger_accept_invalid_certs(true)".to_owned());
    }
    if options.timeout_seconds > 0 {
        let seconds = options.timeout_seconds;
        settings.push(format!(
            ".timeout(std::time::Duration::from_secs({seconds}))"
        ));
    }
    if settings.is_empty() {
        code.line("    let client = reqwest::Client::new();");
        return;
    }
    code.line("    let client = reqwest::Client::builder()");
    for setting in settings {
        code.line(format!("        {setting}"));
    }
    code.line("        .build()?;");
}

fn read(path: &std::path::Path) -> String {
    format!("std::fs::read({})?", literal(&path.display().to_string()))
}

fn part(part: &PreparedPart) -> String {
    let name = literal(&part.name);
    let kind = part
        .content_type
        .as_ref()
        .map_or_else(String::new, |kind| format!(".mime_str({})?", literal(kind)));
    match &part.value {
        PreparedPartValue::Text(text) if kind.is_empty() => {
            format!(".text({name}, {})", literal(text))
        }
        PreparedPartValue::Text(text) => format!(
            ".part({name}, reqwest::multipart::Part::text({}){kind})",
            literal(text)
        ),
        PreparedPartValue::File(path) => format!(
            ".part({name}, reqwest::multipart::Part::bytes({}).file_name({}){kind})",
            read(path),
            literal(&file_name(path))
        ),
    }
}

/// Uses a raw string where that saves escapes.
fn literal(text: &str) -> String {
    let is_raw = text.contains(['"', '\\', '\n'])
        && !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t');
    if !is_raw {
        return format!("{text:?}");
    }
    let mut hashes = String::new();
    while text.contains(&format!("\"{hashes}")) {
        hashes.push('#');
    }
    format!("r{hashes}\"{text}\"{hashes}")
}
