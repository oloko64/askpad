use super::{Code, file_name, quoted};
use crate::prepare::{PreparedBody, PreparedPart, PreparedPartValue, PreparedRequest};

const CHECK: &str = "\tif err != nil {\n\t\tpanic(err)\n\t}";

pub fn generate(request: &PreparedRequest) -> String {
    let mut code = Code::default();
    code.line("package main\n");
    code.line("import (");
    for package in packages(request) {
        code.line(format!("\t\"{package}\""));
    }
    code.line(")\n");
    code.line("func main() {");
    let body = body(&mut code, request);

    let method = quoted(&request.method);
    let url = quoted(request.url.as_str());
    code.line(format!(
        "\trequest, err := http.NewRequest({method}, {url}, {body})"
    ));
    code.line(CHECK);
    for (name, value) in request.plain_headers() {
        if name.eq_ignore_ascii_case("host") {
            code.line(format!("\trequest.Host = {}", quoted(value)));
        } else {
            code.line(format!(
                "\trequest.Header.Add({}, {})",
                quoted(name),
                quoted(value)
            ));
        }
    }
    if matches!(request.body, PreparedBody::Multipart(_)) {
        code.line("\trequest.Header.Set(\"Content-Type\", form.FormDataContentType())");
    }
    if let Some((user, password)) = &request.basic_auth {
        code.line(format!(
            "\trequest.SetBasicAuth({}, {})",
            quoted(user),
            quoted(password)
        ));
    }
    code.line("");
    let client = client(&mut code, request);
    code.line(format!("\tresponse, err := {client}.Do(request)"));
    code.line(CHECK);
    code.line("\tdefer response.Body.Close()");
    code.line("\tcontent, err := io.ReadAll(response.Body)");
    code.line(CHECK);
    code.line("\tfmt.Println(response.Status)");
    code.line("\tfmt.Println(string(content))");
    code.line("}");
    code.0
}

fn packages(request: &PreparedRequest) -> Vec<&'static str> {
    let mut packages = vec!["fmt", "io", "net/http"];
    match &request.body {
        PreparedBody::Empty => {}
        PreparedBody::Text(_) => packages.push("strings"),
        PreparedBody::File(_) => packages.extend(["bytes", "os"]),
        PreparedBody::Multipart(parts) => {
            packages.extend(["bytes", "mime/multipart"]);
            if parts.iter().any(|part| part.content_type.is_some()) {
                packages.push("net/textproto");
            }
            let is_file = |part: &PreparedPart| matches!(part.value, PreparedPartValue::File(_));
            if parts.iter().any(is_file) {
                packages.push("os");
            }
        }
    }
    if !request.options.verify_certificates {
        packages.push("crypto/tls");
    }
    if request.options.timeout_seconds > 0 {
        packages.push("time");
    }
    packages.sort_unstable();
    packages
}

/// Writes the lines that create the body and returns the name to use.
fn body(code: &mut Code, request: &PreparedRequest) -> &'static str {
    match &request.body {
        PreparedBody::Empty => return "nil",
        PreparedBody::Text(text) => {
            code.line(format!(
                "\tbody := strings.NewReader({})",
                text_literal(text)
            ));
        }
        PreparedBody::File(path) => {
            let path = quoted(&path.display().to_string());
            code.line(format!("\tdata, err := os.ReadFile({path})"));
            code.line(CHECK);
            code.line("\tbody := bytes.NewReader(data)");
        }
        PreparedBody::Multipart(parts) => {
            code.line("\tbody := &bytes.Buffer{}");
            code.line("\tform := multipart.NewWriter(body)");
            for value in parts {
                part(code, value);
            }
            code.line("\tform.Close()\n");
        }
    }
    "body"
}

fn part(code: &mut Code, part: &PreparedPart) {
    let name = quoted(&part.name);
    if let (PreparedPartValue::Text(text), None) = (&part.value, &part.content_type) {
        code.line(format!("\tform.WriteField({name}, {})", text_literal(text)));
        return;
    }
    code.line("\t{");
    let data = match &part.value {
        PreparedPartValue::Text(text) => format!("[]byte({})", text_literal(text)),
        PreparedPartValue::File(path) => {
            let path = quoted(&path.display().to_string());
            code.line(format!("\t\tdata, err := os.ReadFile({path})"));
            code.line(indented(CHECK));
            "data".into()
        }
    };
    if let Some(content_type) = &part.content_type {
        let mut disposition = format!("form-data; name=\"{}\"", header_quoted(&part.name));
        if let PreparedPartValue::File(path) = &part.value {
            let file = header_quoted(&file_name(path));
            disposition = format!("{disposition}; filename=\"{file}\"");
        }
        code.line("\t\tpart, err := form.CreatePart(textproto.MIMEHeader{");
        code.line(format!(
            "\t\t\t\"Content-Disposition\": {{{}}},",
            quoted(&disposition)
        ));
        code.line(format!(
            "\t\t\t\"Content-Type\":        {{{}}},",
            quoted(content_type)
        ));
        code.line("\t\t})");
    } else if let PreparedPartValue::File(path) = &part.value {
        let file = quoted(&file_name(path));
        code.line(format!(
            "\t\tpart, err := form.CreateFormFile({name}, {file})"
        ));
    }
    code.line(indented(CHECK));
    code.line(format!("\t\tpart.Write({data})"));
    code.line("\t}");
}

fn indented(text: &str) -> String {
    format!("\t{}", text.replace('\n', "\n\t"))
}

fn header_quoted(text: &str) -> String {
    text.replace('\\', r"\\").replace('"', "\\\"")
}

fn client(code: &mut Code, request: &PreparedRequest) -> &'static str {
    let options = &request.options;
    let mut fields = Vec::new();
    if options.timeout_seconds > 0 {
        fields.push(format!(
            "Timeout: {} * time.Second",
            options.timeout_seconds
        ));
    }
    if !options.follow_redirects {
        fields.push(
            "CheckRedirect: func(*http.Request, []*http.Request) error {\n\t\t\treturn http.ErrUseLastResponse\n\t\t}"
                .to_owned(),
        );
    }
    if !options.verify_certificates {
        fields.push(
            "Transport: &http.Transport{\n\t\t\tTLSClientConfig: &tls.Config{InsecureSkipVerify: true},\n\t\t}"
                .to_owned(),
        );
    }
    if fields.is_empty() {
        return "http.DefaultClient";
    }
    code.line("\tclient := &http.Client{");
    for field in fields {
        code.line(format!("\t\t{field},"));
    }
    code.line("\t}");
    "client"
}

/// Uses a raw string where that saves escapes.
fn text_literal(text: &str) -> String {
    let is_raw = text.contains(['"', '\\', '\n'])
        && !text.contains('`')
        && !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t');
    if is_raw {
        format!("`{text}`")
    } else {
        quoted(text)
    }
}
