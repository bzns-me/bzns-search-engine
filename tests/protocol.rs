use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};

const NOW: i64 = 1_797_000_000;
const DAY: i64 = 86_400;

struct Engine {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    dir: std::path::PathBuf,
    next: u64,
}

impl Engine {
    fn start(name: &str) -> (Engine, Value) {
        let dir = std::env::temp_dir().join(format!("bzns-search-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Engine::open(dir)
    }

    fn open(dir: std::path::PathBuf) -> (Engine, Value) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bzns-search"))
            .arg("--index")
            .arg(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut engine = Engine { child, input, output, dir, next: 0 };
        let hello = engine.read();
        (engine, hello)
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn ask(&mut self, mut request: Value) -> Value {
        self.next += 1;
        request["id"] = json!(self.next);
        writeln!(self.input, "{request}").unwrap();
        let answer = self.read();
        assert_eq!(answer["id"], json!(self.next), "{answer}");
        answer
    }

    fn find(&mut self, mut request: Value) -> Vec<String> {
        request["op"] = json!("query");
        request["now"] = json!(NOW);
        let answer = self.ask(request);
        assert!(answer.get("error").is_none(), "{answer}");
        answer["hits"].as_array().unwrap().iter().map(|h| h["id"].as_str().unwrap().to_string()).collect()
    }

    fn close(mut self) -> std::path::PathBuf {
        drop(self.input);
        self.child.wait().unwrap();
        self.dir
    }
}

fn filled(name: &str) -> Engine {
    let (mut engine, hello) = Engine::start(name);
    assert_eq!(hello["ready"], json!(true));
    assert_eq!(hello["fresh"], json!(true));
    let put = engine.ask(json!({ "op": "put", "docs": [
        { "id": "m1", "source": "email", "channel": "c1", "kind": "mail", "group": "t1",
          "title": "Rechnung 4711 für Oktober",
          "body": "Hallo Anna, anbei die Rechnungen für den Oktober. Viele Grüße Max",
          "by": "Max Müller <max@firma.example>", "date": NOW - 3 * DAY,
          "fields": { "to": ["anna@example.org"], "attachments": ["Rechnung-4711.pdf", "Lieferschein.pdf"] },
          "tags": ["inbox", "attachment"], "data": { "href": "/m1" } },
        { "id": "m2", "source": "email", "channel": "c1", "kind": "mail", "group": "t2",
          "title": "Angebot Solaranlage",
          "body": "Wir gewähren Ihnen einen Rabatt von 10 Prozent auf die Anlage.",
          "by": "Vertrieb <sales@wasser.example>", "fields": { "to": "anna@example.org" }, "date": NOW - 400 * DAY,
          "tags": ["inbox"] },
        { "id": "n1", "source": "chat", "channel": "c2", "kind": "message",
          "body": "Die Rechnung von Max ist bezahlt, das Angebot nehmen wir an.", "by": "anna", "date": NOW - 3600 },
        { "id": "n2", "source": "chat", "channel": "c3", "kind": "message",
          "body": "privat: Rechnung Werkstatt", "by": "anna", "fields": { "assignee": "Carla Weber" }, "date": NOW - 7200 },
    ]}));
    assert_eq!(put["put"], json!(4));
    assert_eq!(engine.ask(json!({ "op": "commit" }))["docs"], json!(4));
    engine
}

#[test]
fn finds_words_stems_typos_and_beginnings() {
    let mut e = filled("words");
    // As written and by its stem, the title above the body.
    assert_eq!(e.find(json!({ "clauses": [{ "text": "rechnungen" }], "kinds": ["mail"] })), ["m1"]);
    // Two letters swapped.
    assert_eq!(e.find(json!({ "clauses": [{ "text": "rehcnung" }] }))[0], "m1");
    assert!(e.find(json!({ "clauses": [{ "text": "rehcnung" }], "fuzzy": false })).is_empty());
    // A word still being typed.
    assert_eq!(e.find(json!({ "clauses": [{ "text": "sola" }], "prefix": true })), ["m2"]);
    assert!(e.find(json!({ "clauses": [{ "text": "sola" }] })).is_empty());
    // Without diacritics.
    assert_eq!(e.find(json!({ "clauses": [{ "field": "by", "text": "muller" }] })), ["m1"]);
    e.close();
}

#[test]
fn narrows_by_fields_tags_dates_and_channels() {
    let mut e = filled("narrow");
    assert_eq!(
        e.find(json!({ "clauses": [{ "field": "by", "text": "max" }, { "text": "oktober" }], "tags": ["attachment"] })),
        ["m1"]
    );
    assert_eq!(e.find(json!({ "clauses": [{ "field": "attachments", "text": "4711" }] })), ["m1"]);
    assert_eq!(
        e.find(json!({ "clauses": [{ "text": "rechnung" }, { "text": "werkstatt", "not": true }], "after": NOW - 30 * DAY })),
        ["m1", "n1"]
    );
    assert_eq!(e.find(json!({ "clauses": [{ "text": "ihnen einen rabatt", "phrase": true }] })), ["m2"]);
    assert!(e.find(json!({ "clauses": [{ "text": "rabatt ihnen", "phrase": true }] })).is_empty());
    let open = e.find(json!({ "clauses": [{ "text": "rechnung" }] }));
    assert!(open.contains(&"n2".to_string()));
    let closed = e.find(json!({ "clauses": [{ "text": "rechnung" }], "not_channels": ["c3"] }));
    assert!(!closed.contains(&"n2".to_string()));
    assert_eq!(e.find(json!({ "clauses": [{ "text": "rechnung" }], "channels": ["c3"] })), ["n2"]);
    // Nothing asked but conditions: the newest first.
    assert_eq!(e.find(json!({ "clauses": [], "limit": 2 })), ["n1", "n2"]);
    assert_eq!(e.find(json!({ "clauses": [], "sort": "date", "before": NOW - DAY })), ["m1", "m2"]);
    e.close();
}

#[test]
fn counts_marks_and_gives_data_back() {
    let mut e = filled("counts");
    let answer = e.ask(json!({ "op": "query", "now": NOW, "facets": true, "kinds": ["mail"],
        "clauses": [{ "text": "rechnung" }] }));
    assert_eq!(answer["total"], json!(1));
    // The counts leave the asked kinds out, so the other kinds show what they hold.
    assert_eq!(answer["kinds"], json!({ "mail": 1, "message": 2 }));
    assert_eq!(answer["channels"], json!({ "c1": 1, "c2": 1, "c3": 1 }));
    let hit = &answer["hits"][0];
    assert_eq!(hit["data"], json!({ "href": "/m1" }));
    assert_eq!(hit["titleMarks"], json!([[0, 8]]));
    assert_eq!(hit["by"], json!("Max Müller <max@firma.example>"));
    assert_eq!(hit["group"], json!("t1"));
    assert_eq!(
        hit["fields"],
        json!({ "attachments": ["Rechnung-4711.pdf", "Lieferschein.pdf"], "to": ["anna@example.org"] })
    );
    let status = e.ask(json!({ "op": "status" }));
    assert_eq!(status["sources"], json!({ "chat": 2, "email": 2 }));
    e.close();
}

#[test]
fn replaces_deletes_and_keeps_across_starts() {
    let mut e = filled("writes");
    e.ask(json!({ "op": "put", "docs": [{ "id": "n1", "source": "chat", "channel": "c2", "kind": "message",
        "body": "ganz anderer Text", "date": NOW }] }));
    e.ask(json!({ "op": "delete", "ids": ["m2"] }));
    e.ask(json!({ "op": "delete", "channel": "c3" }));
    assert_eq!(e.ask(json!({ "op": "commit" }))["docs"], json!(2));
    assert_eq!(e.find(json!({ "clauses": [{ "text": "rechnung" }] })), ["m1"]);
    assert_eq!(e.find(json!({ "clauses": [{ "text": "anderer" }] })), ["n1"]);
    let dir = e.close();
    let (mut again, hello) = Engine::open(dir);
    assert_eq!(hello["fresh"], json!(false));
    assert_eq!(again.find(json!({ "clauses": [{ "text": "anderer" }] })), ["n1"]);
    assert_eq!(again.ask(json!({ "op": "clear" }))["docs"], json!(0));
    assert!(again.ask(json!({ "op": "nonsense" }))["error"].is_string());
    let dir = again.close();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn finds_in_named_fields() {
    let mut e = filled("fields");
    // A field any source may name, asked by its name.
    assert_eq!(e.find(json!({ "clauses": [{ "field": "assignee", "text": "weber" }] })), ["n2"]);
    assert_eq!(e.find(json!({ "clauses": [{ "field": "assignee", "text": "webre" }] })), ["n2"]);
    assert_eq!(e.find(json!({ "clauses": [{ "field": "assignee", "text": "car" }], "prefix": true })), ["n2"]);
    assert_eq!(e.find(json!({ "clauses": [{ "field": "assignee", "text": "carla weber", "phrase": true }] })), ["n2"]);
    assert!(e.find(json!({ "clauses": [{ "field": "assignee", "text": "weber carla", "phrase": true }] })).is_empty());
    // Not found under another field's name.
    assert!(e.find(json!({ "clauses": [{ "field": "to", "text": "weber" }] })).is_empty());
    assert_eq!(e.find(json!({ "clauses": [{ "field": "to", "text": "anna" }], "sort": "date" })), ["m1", "m2"]);
    assert_eq!(e.find(json!({ "clauses": [{ "field": "attachments", "text": "lieferschein" }] })), ["m1"]);
    // A word asked of no field finds a named field's text too.
    assert_eq!(e.find(json!({ "clauses": [{ "text": "lieferschein" }] })), ["m1"]);
    assert_eq!(e.find(json!({ "clauses": [{ "text": "carla" }] })), ["n2"]);
    // A name that is no word of a query is refused, in an entry and in a clause.
    let bad = e.ask(json!({ "op": "put", "docs": [{ "id": "x", "fields": { "Not A Name": "v" } }] }));
    assert_eq!(bad["error"], json!("doc.field: Not A Name"));
    let asked = e.ask(json!({ "op": "query", "clauses": [{ "field": "a.b", "text": "v" }] }));
    assert_eq!(asked["error"], json!("clause.field: a.b"));
    e.close();
}

#[test]
fn shows_where_it_was_found_and_marks_it() {
    let (mut e, _) = Engine::start("found");
    let long = format!(
        "{} Die Rechnungen für Oktober liegen bei, die Mahnung vom September ist erledigt. {}",
        "Vorspann ohne Belang. ".repeat(40),
        "Nachspann ohne Belang. ".repeat(40)
    );
    e.ask(json!({ "op": "put", "docs": [
        { "id": "a", "source": "s", "channel": "c", "kind": "mail", "title": "Dienstplan Dezember", "body": long, "date": NOW },
    ]}));
    e.ask(json!({ "op": "commit" }));
    let hit = |e: &mut Engine, request: Value| {
        let mut request = request;
        request["op"] = json!("query");
        request["now"] = json!(NOW);
        e.ask(request)["hits"][0].clone()
    };
    let marked = |hit: &Value, of: &str| -> Vec<String> {
        let text: Vec<u16> = hit[of]["text"].as_str().unwrap_or("").encode_utf16().collect();
        hit[of]["marks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| String::from_utf16(&text[m[0].as_u64().unwrap() as usize..m[1].as_u64().unwrap() as usize]).unwrap())
            .collect()
    };
    // The piece stands around what was found, far into the text, and not at its beginning.
    let found = hit(&mut e, json!({ "clauses": [{ "text": "mahnung" }] }));
    let text = found["snippet"]["text"].as_str().unwrap();
    assert!(text.starts_with('…') && text.ends_with('…'), "{text}");
    assert!(text.len() < 300, "{text}");
    assert_eq!(marked(&found, "snippet"), ["Mahnung"]);
    // By its stem, as a beginning while it is typed, and with letters swapped.
    assert_eq!(marked(&hit(&mut e, json!({ "clauses": [{ "text": "rechnung" }] })), "snippet"), ["Rechnungen"]);
    assert_eq!(
        marked(&hit(&mut e, json!({ "clauses": [{ "text": "okt" }], "prefix": true })), "snippet"),
        ["Oktober"]
    );
    assert_eq!(marked(&hit(&mut e, json!({ "clauses": [{ "text": "mahnnug" }] })), "snippet"), ["Mahnung"]);
    // Two words: the piece holds both, each marked.
    let both = hit(&mut e, json!({ "clauses": [{ "text": "oktober september" }] }));
    assert_eq!(marked(&both, "snippet"), ["Oktober", "September"]);
    // In the title too, also as a beginning.
    let title = hit(&mut e, json!({ "clauses": [{ "text": "di" }], "prefix": true }));
    assert_eq!(title["titleMarks"], json!([[0, 10]]));
    // Nothing of the text found (the title was): its beginning, cut.
    let only = hit(&mut e, json!({ "clauses": [{ "text": "dienstplan" }] }));
    let head = only["snippet"]["text"].as_str().unwrap();
    assert!(head.starts_with("Vorspann") && head.ends_with('…'), "{head}");
    assert_eq!(only["snippet"]["marks"], json!([]));
    // Asked for the beginning, as a list of mails shows a mail: what was found far in is not in it.
    let start = hit(&mut e, json!({ "clauses": [{ "text": "mahnung" }], "piece": "start" }));
    assert!(start["snippet"]["text"].as_str().unwrap().starts_with("Vorspann"));
    assert_eq!(start["snippet"]["marks"], json!([]));
    let near = hit(&mut e, json!({ "clauses": [{ "text": "belang" }], "piece": "start" }));
    assert!(marked(&near, "snippet").iter().all(|m| m == "Belang") && !marked(&near, "snippet").is_empty());
    e.close();
}
