use std::ops::Bound;

use serde_json::{json, Map, Value};
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, FuzzyTermQuery, Occur, PhraseQuery, Query, RangeQuery,
    TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption, Value as _};
use tantivy::{DocId, Score, SegmentReader, TantivyDocument, Term};

use crate::index::{Engine, FOLD, STEM};

/// A word shorter than this is never matched loosely: one changed letter of four finds too much.
const FUZZY_FROM: usize = 5;

type Clause = (Occur, Box<dyn Query>);

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(one)) => vec![one.clone()],
        _ => vec![],
    }
}

fn tokens(engine: &Engine, tokenizer: &str, text: &str) -> Vec<String> {
    let mut analyzer = engine.index.tokenizers().get(tokenizer).expect("registered at open");
    let mut stream = analyzer.token_stream(text);
    let mut out = vec![];
    while let Some(token) = stream.next() {
        out.push(token.text.clone());
    }
    out
}

fn boosted(query: Box<dyn Query>, boost: Score) -> Box<dyn Query> {
    Box::new(BoostQuery::new(query, boost))
}

/// Where a word is looked for: a field of the entry, or one of its named fields.
#[derive(Clone)]
enum Place {
    Own(Field),
    Named(Field, String),
}

impl Place {
    fn term(&self, text: &str) -> Term {
        match self {
            Place::Own(field) => Term::from_field_text(*field, text),
            Place::Named(field, name) => {
                let mut term = Term::from_field_json_path(*field, name, false);
                term.append_type_and_str(text);
                term
            }
        }
    }
}

fn term(field: Field, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(Term::from_field_text(field, text), IndexRecordOption::WithFreqs))
}

fn found(place: &Place, text: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(place.term(text), IndexRecordOption::WithFreqs))
}

/// A condition that narrows the hits and says nothing of their order.
fn filter(query: Box<dyn Query>) -> Box<dyn Query> {
    Box::new(ConstScoreQuery::new(query, 0.0))
}

fn any_of(field: Field, values: &[String]) -> Box<dyn Query> {
    let terms: Vec<Clause> = values.iter().map(|v| (Occur::Should, term(field, v))).collect();
    filter(Box::new(BooleanQuery::new(terms)))
}

/// The fields a clause looks in: as written with their weight, and their stemmed twins.
struct Scope {
    plain: Vec<(Place, Score)>,
    stemmed: Vec<(Field, Score)>,
}

fn scope(engine: &Engine, field: &str) -> Result<Scope, String> {
    let f = &engine.fields;
    Ok(match field {
        "" | "any" => Scope {
            plain: vec![
                (Place::Own(f.title), 3.0),
                (Place::Own(f.body), 1.0),
                (Place::Own(f.by), 2.0),
                (Place::Own(f.fields_text), 1.2),
            ],
            stemmed: vec![(f.title_stem, 2.0), (f.body_stem, 0.7)],
        },
        "title" => Scope { plain: vec![(Place::Own(f.title), 1.0)], stemmed: vec![(f.title_stem, 0.7)] },
        "body" => Scope { plain: vec![(Place::Own(f.body), 1.0)], stemmed: vec![(f.body_stem, 0.7)] },
        "by" => Scope { plain: vec![(Place::Own(f.by), 1.0)], stemmed: vec![] },
        named if crate::index::field_name(named) => {
            Scope { plain: vec![(Place::Named(f.fields, named.to_string()), 1.0)], stemmed: vec![] }
        }
        other => return Err(format!("clause.field: {other}")),
    })
}

/// One word in its fields: as written, by its stem, with one letter changed, and as a beginning
/// where the person is still typing it.
fn word(scope: &Scope, plain: &str, stem: Option<&String>, fuzzy: bool, prefix: bool) -> Box<dyn Query> {
    let mut any: Vec<Clause> = vec![];
    for (place, weight) in &scope.plain {
        any.push((Occur::Should, boosted(found(place, plain), *weight)));
        let letters = plain.chars().count();
        if fuzzy && letters >= FUZZY_FROM && plain.chars().any(char::is_alphabetic) {
            let loose = FuzzyTermQuery::new(place.term(plain), 1, true);
            any.push((Occur::Should, boosted(Box::new(loose), weight * 0.2)));
        }
        if prefix && letters >= 2 {
            let begins = FuzzyTermQuery::new_prefix(place.term(plain), 0, true);
            any.push((Occur::Should, boosted(Box::new(begins), weight * 0.5)));
        }
    }
    if let Some(stem) = stem {
        for (field, weight) in &scope.stemmed {
            any.push((Occur::Should, boosted(term(*field, stem), *weight)));
        }
    }
    Box::new(BooleanQuery::new(any))
}

fn phrase(scope: &Scope, words: &[String]) -> Box<dyn Query> {
    let mut any: Vec<Clause> = vec![];
    for (place, weight) in &scope.plain {
        let query: Box<dyn Query> = if words.len() == 1 {
            found(place, &words[0])
        } else {
            Box::new(PhraseQuery::new(words.iter().map(|w| place.term(w)).collect()))
        };
        any.push((Occur::Should, boosted(query, *weight)));
    }
    Box::new(BooleanQuery::new(any))
}

/// The query of a request; `narrowed` leaves out the kinds and channels asked for, so the counts
/// beside the hits say what the other kinds and channels hold.
fn build(engine: &Engine, request: &Value, narrowed: bool) -> Result<Box<dyn Query>, String> {
    let f = &engine.fields;
    let fuzzy = request.get("fuzzy").and_then(Value::as_bool).unwrap_or(true);
    let typing = request.get("prefix").and_then(Value::as_bool).unwrap_or(false);
    let empty = vec![];
    let clauses = request.get("clauses").and_then(Value::as_array).unwrap_or(&empty);
    let last_positive = clauses
        .iter()
        .rposition(|c| !c.get("not").and_then(Value::as_bool).unwrap_or(false));

    let mut all: Vec<Clause> = vec![];
    let mut positive = false;
    for (at, clause) in clauses.iter().enumerate() {
        let text = clause.get("text").and_then(Value::as_str).unwrap_or("");
        let scope = scope(engine, clause.get("field").and_then(Value::as_str).unwrap_or("any"))?;
        let not = clause.get("not").and_then(Value::as_bool).unwrap_or(false);
        let plain = tokens(engine, FOLD, text);
        if plain.is_empty() {
            continue;
        }
        let query: Box<dyn Query> = if clause.get("phrase").and_then(Value::as_bool).unwrap_or(false) {
            phrase(&scope, &plain)
        } else {
            let stems = tokens(engine, STEM, text);
            let aligned = stems.len() == plain.len();
            let words: Vec<Clause> = plain
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    let begins = typing && !not && Some(at) == last_positive && i + 1 == plain.len();
                    let stem = if aligned { stems.get(i) } else { None };
                    (Occur::Must, word(&scope, w, stem, fuzzy && !not, begins))
                })
                .collect();
            Box::new(BooleanQuery::new(words))
        };
        if not {
            all.push((Occur::MustNot, query));
        } else {
            positive = true;
            all.push((Occur::Must, query));
        }
    }
    if !positive {
        all.push((Occur::Must, Box::new(AllQuery)));
    }

    let sources = strings(request, "sources");
    if !sources.is_empty() {
        all.push((Occur::Must, any_of(f.source, &sources)));
    }
    if narrowed {
        let kinds = strings(request, "kinds");
        if !kinds.is_empty() {
            all.push((Occur::Must, any_of(f.kind, &kinds)));
        }
        let channels = strings(request, "channels");
        if !channels.is_empty() {
            all.push((Occur::Must, any_of(f.channel, &channels)));
        }
    }
    for channel in strings(request, "not_channels") {
        all.push((Occur::MustNot, term(f.channel, &channel)));
    }
    for tag in strings(request, "tags") {
        all.push((Occur::Must, filter(term(f.tags, &tag))));
    }
    for tag in strings(request, "not_tags") {
        all.push((Occur::MustNot, term(f.tags, &tag)));
    }
    let after = request.get("after").and_then(Value::as_i64);
    let before = request.get("before").and_then(Value::as_i64);
    if after.is_some() || before.is_some() {
        let lower = after.map_or(Bound::Unbounded, |v| Bound::Included(Term::from_field_i64(f.date, v)));
        let upper = before.map_or(Bound::Unbounded, |v| Bound::Excluded(Term::from_field_i64(f.date, v)));
        all.push((Occur::Must, filter(Box::new(RangeQuery::new(lower, upper)))));
    }
    Ok(Box::new(BooleanQuery::new(all)))
}

pub fn buckets(counted: &Value, name: &str) -> Value {
    let mut out = Map::new();
    if let Some(list) = counted.get(name).and_then(|a| a.get("buckets")).and_then(Value::as_array) {
        for bucket in list {
            if let (Some(key), Some(count)) = (bucket.get("key").and_then(Value::as_str), bucket.get("doc_count")) {
                out.insert(key.to_string(), count.clone());
            }
        }
    }
    Value::Object(out)
}

/// Offsets in UTF-16 units, as the caller's strings count.
fn marks(text: &str, ranges: &[std::ops::Range<usize>]) -> Vec<[usize; 2]> {
    ranges
        .iter()
        .map(|r| [text[..r.start].encode_utf16().count(), text[..r.end].encode_utf16().count()])
        .collect()
}

fn first<'a>(doc: &'a TantivyDocument, field: Field) -> &'a str {
    doc.get_first(field).and_then(|v| v.as_str()).unwrap_or("")
}

fn every(doc: &TantivyDocument, field: Field) -> Vec<String> {
    doc.get_all(field).filter_map(|v| v.as_str()).map(str::to_string).collect()
}

pub fn run(engine: &Engine, request: &Value) -> Result<Value, String> {
    let f = &engine.fields;
    let searcher = engine.reader.searcher();
    let query = build(engine, request, true)?;
    let limit = request.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as usize;
    let offset = request.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let by_date = request.get("sort").and_then(Value::as_str) == Some("date");
    let recency = request.get("recency").and_then(Value::as_f64).unwrap_or(0.5);
    let now = request.get("now").and_then(Value::as_i64).unwrap_or(0);

    let top = TopDocs::with_limit(limit).and_offset(offset).tweak_score(move |segment: &SegmentReader| {
        let dates = segment.fast_fields().i64("date").expect("a fast field of the schema").first_or_default_col(0);
        move |doc: DocId, score: Score| -> f64 {
            let date = dates.get_val(doc);
            if by_date {
                return date as f64;
            }
            let days = ((now - date).max(0) as f64) / 86_400.0;
            let fresh = 1.0 / (1.0 + days / 180.0);
            // The date decides among equal scores, as when nothing but conditions was asked.
            (score as f64) * (1.0 + recency * fresh) + (date as f64) * 1e-12
        }
    });
    let (hits, total) = searcher.search(&query, &(top, Count)).map_err(err)?;

    let from_start = request.get("piece").and_then(Value::as_str) == Some("start");
    // What the query's words are found by, in a title and a text alike.
    let fuzzy = request.get("fuzzy").and_then(Value::as_bool).unwrap_or(true);
    let typing = request.get("prefix").and_then(Value::as_bool).unwrap_or(false);
    let empty = vec![];
    let clauses = request.get("clauses").and_then(Value::as_array).unwrap_or(&empty);
    let positive = |c: &Value| !c.get("not").and_then(Value::as_bool).unwrap_or(false);
    let last_positive = clauses.iter().rposition(positive);
    let mut needles = vec![];
    for (at, clause) in clauses.iter().enumerate() {
        let field = clause.get("field").and_then(Value::as_str).unwrap_or("any");
        if !positive(clause) || !matches!(field, "" | "any" | "title" | "body") {
            continue;
        }
        let text = clause.get("text").and_then(Value::as_str).unwrap_or("");
        let phrase = clause.get("phrase").and_then(Value::as_bool).unwrap_or(false);
        needles.extend(crate::found::needles(
            engine,
            text,
            typing && Some(at) == last_positive && !phrase,
            fuzzy && !phrase,
        ));
    }

    let mut out = vec![];
    for (score, address) in hits {
        let doc: TantivyDocument = searcher.doc(address).map_err(err)?;
        let title = first(&doc, f.title);
        let body = first(&doc, f.body);
        let (shown, shown_marks) =
            crate::found::piece(body, &crate::found::ranges(engine, body, &needles), 260, from_start);
        let snippet = json!({ "text": shown, "marks": marks(&shown, &shown_marks) });
        let title_marks = marks(title, &crate::found::ranges(engine, title, &needles));
        let data: Value = serde_json::from_str(first(&doc, f.data)).unwrap_or(Value::Null);
        let fields: Value = serde_json::from_str(first(&doc, f.fields_kept)).unwrap_or_else(|_| json!({}));
        out.push(json!({
            "id": first(&doc, f.id),
            "score": score,
            "source": first(&doc, f.source),
            "channel": first(&doc, f.channel),
            "kind": first(&doc, f.kind),
            "group": first(&doc, f.group),
            "title": title,
            "titleMarks": title_marks,
            "by": first(&doc, f.by),
            "fields": fields,
            "date": doc.get_first(f.date).and_then(|v| v.as_i64()).unwrap_or(0),
            "tags": every(&doc, f.tags),
            "snippet": snippet,
            "data": data,
        }));
    }

    let mut answer = json!({ "total": total, "hits": out });
    if request.get("facets").and_then(Value::as_bool).unwrap_or(false) {
        let wide = build(engine, request, false)?;
        let aggs: tantivy::aggregation::agg_req::Aggregations = serde_json::from_value(json!({
            "kind": { "terms": { "field": "kind", "size": 50 } },
            "channel": { "terms": { "field": "channel", "size": 200 } },
        }))
        .map_err(err)?;
        let collector = tantivy::aggregation::AggregationCollector::from_aggs(aggs, Default::default());
        let counted = serde_json::to_value(searcher.search(&wide, &collector).map_err(err)?).map_err(err)?;
        answer["kinds"] = buckets(&counted, "kind");
        answer["channels"] = buckets(&counted, "channel");
    }
    Ok(answer)
}
