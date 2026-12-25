//! Splitting a typed URL into its parts and building the URL that is sent.

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use url::Url;

use crate::model::KeyValue;

/// Characters that would change the meaning of a query if sent as they are.
const QUERY: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'\'')
    .add(b'+')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Moves the query of a URL into rows with decoded values. The fragment is
/// dropped, since it is never sent.
pub fn split_query(text: &str) -> (String, Vec<KeyValue>) {
    let Some((base, query)) = text.split_once('?') else {
        return (text.to_owned(), Vec::new());
    };
    let query = query.split_once('#').map_or(query, |(query, _)| query);
    let params = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            KeyValue::new(decode(name), decode(value))
        })
        .collect();
    (base.to_owned(), params)
}

pub(crate) fn decode(text: &str) -> String {
    let text = text.replace('+', " ");
    percent_decode_str(&text)
        .decode_utf8()
        .map_or_else(|_| text.clone(), Into::into)
}

/// Encodes pairs for a query or for a URL-encoded form body.
pub fn encode_pairs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (name, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        out.extend(utf8_percent_encode(name, QUERY));
        out.push('=');
        out.extend(utf8_percent_encode(value, QUERY));
    }
    out
}

/// Parses a URL as people type it. Without a scheme, `http` is used for this
/// computer and for IP addresses, and `https` for everything else.
pub fn parse<'a>(
    text: &str,
    params: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Url, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("The URL is empty".into());
    }
    let with_scheme = if text.contains("://") {
        text.to_owned()
    } else {
        format!("{}://{text}", default_scheme(text))
    };
    let mut url =
        Url::parse(&with_scheme).map_err(|error| format!("Invalid URL \"{text}\": {error}"))?;
    if url.host_str().is_none_or(str::is_empty) {
        return Err(format!("The URL \"{text}\" has no host"));
    }

    let encoded = encode_pairs(params);
    if !encoded.is_empty() {
        let query = match url.query() {
            Some(query) if !query.is_empty() => format!("{query}&{encoded}"),
            _ => encoded,
        };
        url.set_query(Some(&query));
    }
    url.set_fragment(None);
    Ok(url)
}

fn default_scheme(text: &str) -> &'static str {
    let authority = text.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if authority.starts_with('[') {
        return "http";
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    let is_local = host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host.parse::<std::net::Ipv4Addr>().is_ok();
    if is_local { "http" } else { "https" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(params: &[KeyValue]) -> Vec<(&str, &str)> {
        params
            .iter()
            .map(|p| (p.name.as_str(), p.value.as_str()))
            .collect()
    }

    #[test]
    fn splits_and_decodes_a_query() {
        let (base, params) = split_query("https://a.io/x?q=a%20b+c&empty=&flag&&t={{token}}#top");
        assert_eq!(base, "https://a.io/x");
        assert_eq!(
            pairs(&params),
            [
                ("q", "a b c"),
                ("empty", ""),
                ("flag", ""),
                ("t", "{{token}}")
            ]
        );
    }

    #[test]
    fn keeps_text_that_is_not_valid_encoding() {
        assert_eq!(split_query("a?x=100%&y=%ff").1[0].value, "100%");
        assert_eq!(split_query("a?x=100%&y=%ff").1[1].value, "%ff");
    }

    #[test]
    fn values_are_encoded_once() {
        for value in ["a b", "100%", "%20", "a&b=c", "a+b", "é/日本?", "#"] {
            let url = parse("a.io", [("v", value)]).unwrap();
            let (_, params) = split_query(url.as_str());
            assert_eq!(params[0].value, value, "{url}");
        }
    }

    #[test]
    fn keeps_a_query_that_came_from_a_variable() {
        let url = parse("https://a.io/x?a=1", [("b", "2")]).unwrap();
        assert_eq!(url.as_str(), "https://a.io/x?a=1&b=2");
    }

    #[test]
    fn adds_a_scheme() {
        for (text, expected) in [
            ("localhost:3000/x", "http://localhost:3000/x"),
            ("127.0.0.1:80", "http://127.0.0.1/"),
            ("[::1]:8080/a", "http://[::1]:8080/a"),
            ("api.localhost/a", "http://api.localhost/a"),
            ("example.com:8443/a", "https://example.com:8443/a"),
            (" http://a.io ", "http://a.io/"),
            ("a.io/login?next=b", "https://a.io/login?next=b"),
        ] {
            assert_eq!(parse(text, []).unwrap().as_str(), expected);
        }
    }

    #[test]
    fn explains_bad_urls() {
        assert!(parse("", []).unwrap_err().contains("empty"));
        assert!(parse("http://", []).is_err());
        assert!(parse("a b.io", []).unwrap_err().contains("a b.io"));
    }
}
