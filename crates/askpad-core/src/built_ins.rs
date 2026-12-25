//! Variables that always exist, such as `{{$uuid}}`.

use jiff::Timestamp;
use uuid::Uuid;

/// Names with what they stand for. The ones that Postman also knows have its names.
pub const BUILT_INS: [(&str, &str); 22] = [
    ("$uuid", "A random UUID"),
    ("$timestamp", "Seconds since 1970"),
    ("$timestampMs", "Milliseconds since 1970"),
    ("$isoTimestamp", "Date and time in UTC"),
    ("$date", "Date in UTC"),
    ("$randomInt", "A number from 0 to 1000"),
    ("$randomBoolean", "true or false"),
    ("$randomString", "16 letters and digits"),
    ("$randomPassword", "A password with 15 letters and digits"),
    ("$randomFirstName", "A first name"),
    ("$randomLastName", "A last name"),
    ("$randomFullName", "A first and a last name"),
    ("$randomUserName", "A user name"),
    ("$randomEmail", "An email address that belongs to nobody"),
    (
        "$randomPhoneNumber",
        "A phone number that belongs to nobody",
    ),
    ("$randomCity", "A city"),
    ("$randomCountry", "A country"),
    ("$randomUrl", "An address below example.com"),
    ("$randomIP", "An IP address that belongs to nobody"),
    ("$randomColor", "The name of a color"),
    ("$randomWord", "A word"),
    ("$randomLoremSentence", "A sentence of placeholder text"),
];

const FIRST_NAMES: [&str; 20] = [
    "Ana", "Ben", "Carla", "Daniel", "Elena", "Felix", "Grace", "Hugo", "Ines", "Jonas", "Kira",
    "Liam", "Maya", "Noah", "Olivia", "Pedro", "Rosa", "Samir", "Tara", "Yuki",
];
const LAST_NAMES: [&str; 20] = [
    "Almeida", "Baker", "Costa", "Diaz", "Evans", "Fischer", "Garcia", "Hansen", "Ito", "Jensen",
    "Kim", "Lopez", "Meyer", "Novak", "Okafor", "Patel", "Rossi", "Silva", "Tanaka", "Weber",
];
const CITIES: [&str; 16] = [
    "Amsterdam",
    "Berlin",
    "Buenos Aires",
    "Cairo",
    "Chicago",
    "Lagos",
    "Lisbon",
    "London",
    "Mumbai",
    "Oslo",
    "Paris",
    "Recife",
    "Seoul",
    "Sydney",
    "Tokyo",
    "Toronto",
];
const COUNTRIES: [&str; 16] = [
    "Argentina",
    "Australia",
    "Brazil",
    "Canada",
    "Egypt",
    "France",
    "Germany",
    "India",
    "Italy",
    "Japan",
    "Mexico",
    "Nigeria",
    "Norway",
    "Portugal",
    "South Korea",
    "Spain",
];
const COLORS: [&str; 12] = [
    "black", "blue", "brown", "cyan", "gray", "green", "orange", "pink", "purple", "red", "white",
    "yellow",
];
const WORDS: [&str; 16] = [
    "anchor", "bridge", "candle", "desert", "engine", "forest", "garden", "harbor", "island",
    "jacket", "kitchen", "lantern", "mountain", "notebook", "orchard", "planet",
];
const LOREM: [&str; 16] = [
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "tempor",
    "incididunt",
    "labore",
    "magna",
    "aliqua",
    "veniam",
    "nostrud",
];
/// Networks that are reserved for examples.
const NETWORKS: [&str; 3] = ["192.0.2", "198.51.100", "203.0.113"];

pub fn is_built_in(name: &str) -> bool {
    description(name).is_some()
}

pub fn description(name: &str) -> Option<&'static str> {
    let found = BUILT_INS.iter().find(|(other, _)| *other == name);
    found.map(|(_, description)| *description)
}

/// A new value. A preview gets the same random values every time.
pub(crate) fn value(name: &str, is_preview: bool) -> Option<String> {
    let mut step = 0;
    let mut below = |count: usize| {
        if is_preview {
            step += 7;
            return step % count;
        }
        // These bits of a UUID come straight from the random numbers of the system.
        let bits = Uuid::new_v4().as_u64_pair().1 & (u64::MAX >> 2);
        (bits % count as u64) as usize
    };
    let now = Timestamp::now();
    Some(match name {
        "$uuid" if is_preview => Uuid::nil().to_string(),
        "$uuid" => Uuid::new_v4().to_string(),
        "$timestamp" => now.as_second().to_string(),
        "$timestampMs" => now.as_millisecond().to_string(),
        "$isoTimestamp" => format!("{now:.3}"),
        "$date" => now.strftime("%Y-%m-%d").to_string(),
        "$randomInt" => below(1001).to_string(),
        "$randomBoolean" => (below(2) == 1).to_string(),
        "$randomString" => letters(16, &mut below),
        "$randomPassword" => letters(15, &mut below),
        "$randomFirstName" => pick(&FIRST_NAMES, &mut below).to_owned(),
        "$randomLastName" => pick(&LAST_NAMES, &mut below).to_owned(),
        "$randomFullName" => {
            let first = pick(&FIRST_NAMES, &mut below);
            format!("{first} {}", pick(&LAST_NAMES, &mut below))
        }
        "$randomUserName" => user_name(&mut below),
        "$randomEmail" => format!("{}@example.com", user_name(&mut below)),
        "$randomPhoneNumber" => format!("+1-{}-555-01{:02}", 201 + below(700), below(100)),
        "$randomCity" => pick(&CITIES, &mut below).to_owned(),
        "$randomCountry" => pick(&COUNTRIES, &mut below).to_owned(),
        "$randomUrl" => {
            let first = pick(&WORDS, &mut below);
            format!("https://example.com/{first}/{}", pick(&WORDS, &mut below))
        }
        "$randomIP" => format!("{}.{}", pick(&NETWORKS, &mut below), 1 + below(254)),
        "$randomColor" => pick(&COLORS, &mut below).to_owned(),
        "$randomWord" => pick(&WORDS, &mut below).to_owned(),
        "$randomLoremSentence" => {
            let words: Vec<_> = (0..8).map(|_| pick(&LOREM, &mut below)).collect();
            let sentence = words.join(" ");
            format!("{}{}.", sentence[..1].to_uppercase(), &sentence[1..])
        }
        _ => return None,
    })
}

fn pick(list: &[&'static str], below: &mut impl FnMut(usize) -> usize) -> &'static str {
    list[below(list.len())]
}

fn letters(count: usize, below: &mut impl FnMut(usize) -> usize) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    (0..count)
        .map(|_| char::from(LETTERS[below(LETTERS.len())]))
        .collect()
}

fn user_name(below: &mut impl FnMut(usize) -> usize) -> String {
    let first = pick(&FIRST_NAMES, below);
    let last = pick(&LAST_NAMES, below);
    format!("{first}.{last}{}", below(10_000)).to_lowercase()
}

#[cfg(test)]
mod tests {
    use regex::Regex;

    use super::*;

    #[test]
    fn every_name_has_a_value_of_its_kind() {
        let patterns = [
            ("$uuid", r"[0-9a-f-]{36}"),
            ("$timestamp", r"\d{10}"),
            ("$timestampMs", r"\d{13}"),
            ("$isoTimestamp", r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z"),
            ("$date", r"\d{4}-\d\d-\d\d"),
            ("$randomInt", r"\d{1,3}|1000"),
            ("$randomBoolean", "true|false"),
            ("$randomString", "[A-Za-z0-9]{16}"),
            ("$randomPassword", "[A-Za-z0-9]{15}"),
            ("$randomFullName", "[A-Z][a-z]+ [A-Z][a-z]+"),
            ("$randomUserName", r"[a-z]+\.[a-z]+\d{1,4}"),
            ("$randomEmail", r"[a-z]+\.[a-z]+\d{1,4}@example\.com"),
            ("$randomPhoneNumber", r"\+1-\d{3}-555-01\d\d"),
            ("$randomUrl", "https://example.com/[a-z]+/[a-z]+"),
            (
                "$randomIP",
                r"(192\.0\.2|198\.51\.100|203\.0\.113)\.\d{1,3}",
            ),
            ("$randomLoremSentence", r"[A-Z][a-z]+( [a-z]+){7}\."),
        ];
        for (name, _) in BUILT_INS {
            let own = patterns.iter().find(|(other, _)| *other == name);
            let pattern = own.map_or("[A-Za-z]+( [A-Za-z]+)?", |(_, pattern)| pattern);
            let pattern = Regex::new(&format!("^({pattern})$")).unwrap();
            for is_preview in [true, false, false, false] {
                let value = value(name, is_preview).unwrap();
                assert!(pattern.is_match(&value), "{name}: {value}");
            }
        }
        assert_eq!(value("$nope", false), None);
    }

    #[test]
    fn only_previews_stand_still() {
        for name in ["$uuid", "$randomString", "$randomEmail"] {
            assert_eq!(value(name, true), value(name, true));
            assert_ne!(value(name, false), value(name, false));
        }
    }
}
