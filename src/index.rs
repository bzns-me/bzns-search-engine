use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use serde_json::{json, Value};
use tantivy::collector::Count;
use tantivy::query::{AllQuery, BooleanQuery, Occur, Query, TermQuery};
use tantivy::schema::{
    Field, IndexRecordOption, JsonObjectOptions, OwnedValue, Schema, TextFieldIndexing, TextOptions, FAST, INDEXED,
    STORED, STRING,
};
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, TextAnalyzer,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

/// Raised whenever the fields or the tokenizers change: an index of another version is dropped
/// and its caller fills it again.
pub const SCHEMA_VERSION: u32 = 2;

/// Text as written, lower case and without diacritics.
pub const FOLD: &str = "fold";
/// The same, stemmed for German.
pub const STEM: &str = "stem";

/// The most text kept of one entry; what lies beyond is neither found nor shown.
const BODY_LIMIT: usize = 400_000;

pub struct Fields {
    pub id: Field,
    pub source: Field,
    pub channel: Field,
    pub kind: Field,
    pub group: Field,
    pub tags: Field,
    pub date: Field,
    pub title: Field,
    pub title_stem: Field,
    pub body: Field,
    pub body_stem: Field,
    pub by: Field,
    pub fields: Field,
    pub fields_text: Field,
    pub fields_kept: Field,
    pub data: Field,
}

pub struct Engine {
    pub index: Index,
    pub reader: IndexReader,
    pub fields: Fields,
    writer: Mutex<IndexWriter>,
}

fn text(tokenizer: &str, stored: bool) -> TextOptions {
    let options = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(tokenizer)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    if stored {
        options.set_stored()
    } else {
        options
    }
}

fn schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let fields = Fields {
        id: b.add_text_field("id", STRING | STORED),
        source: b.add_text_field("source", STRING | STORED | FAST),
        channel: b.add_text_field("channel", STRING | STORED | FAST),
        kind: b.add_text_field("kind", STRING | STORED | FAST),
        group: b.add_text_field("group", STRING | STORED),
        tags: b.add_text_field("tags", STRING | STORED),
        date: b.add_i64_field("date", INDEXED | STORED | FAST),
        title: b.add_text_field("title", text(FOLD, true)),
        title_stem: b.add_text_field("title_stem", text(STEM, false)),
        body: b.add_text_field("body", text(FOLD, true)),
        body_stem: b.add_text_field("body_stem", text(STEM, false)),
        by: b.add_text_field("by", text(FOLD, true)),
        fields: b.add_json_field(
            "fields",
            JsonObjectOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(FOLD)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            ),
        ),
        // Every named field once more as one text, for a word asked of no field in particular.
        fields_text: b.add_text_field("fields_text", text(FOLD, false)),
        fields_kept: b.add_text_field("fields_kept", STORED),
        data: b.add_text_field("data", STORED),
    };
    (b.build(), fields)
}

fn register_tokenizers(index: &Index) {
    let fold = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(60))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build();
    // Stemmed before folding: the German stemmer reads the umlauts.
    let stem = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(60))
        .filter(LowerCaser)
        .filter(Stemmer::new(Language::German))
        .filter(AsciiFoldingFilter)
        .build();
    index.tokenizers().register(FOLD, fold);
    index.tokenizers().register(STEM, stem);
}

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(one)) => vec![one.clone()],
        _ => vec![],
    }
}

/// A field's name: a lowercase letter, then lowercase letters, digits, `_` and `-`, so that it
/// is a word of a query and never one of the entry's own fields by another spelling.
pub fn field_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && name.len() <= 40
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn cut(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl Engine {
    /// Opens the index of a folder, or makes it; the second value says that it starts empty.
    pub fn open(dir: &Path) -> Result<(Engine, bool), String> {
        let stamp = dir.join("schema-version");
        let wanted = SCHEMA_VERSION.to_string();
        let current = std::fs::read_to_string(&stamp).unwrap_or_default();
        let mut fresh = false;
        if current.trim() != wanted {
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(err)?;
            }
            fresh = true;
        }
        std::fs::create_dir_all(dir).map_err(err)?;
        let (schema, fields) = schema();
        let directory = tantivy::directory::MmapDirectory::open(dir).map_err(err)?;
        let index = Index::open_or_create(directory, schema).map_err(err)?;
        register_tokenizers(&index);
        std::fs::write(&stamp, wanted).map_err(err)?;
        let writer: IndexWriter = index.writer(200_000_000).map_err(err)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(err)?;
        Ok((Engine { index, reader, fields, writer: Mutex::new(writer) }, fresh))
    }

    /// Writes entries, each in the place of the one with its `id`.
    pub fn put(&self, request: &Value) -> Result<Value, String> {
        let docs = request.get("docs").and_then(Value::as_array).ok_or("request.docs")?;
        let f = &self.fields;
        let writer = self.writer.lock().unwrap();
        let mut count = 0;
        for entry in docs {
            let id = string(entry, "id");
            if id.is_empty() {
                return Err("doc.id".into());
            }
            writer.delete_term(Term::from_field_text(f.id, id));
            let mut doc = TantivyDocument::default();
            doc.add_text(f.id, id);
            doc.add_text(f.source, string(entry, "source"));
            doc.add_text(f.channel, string(entry, "channel"));
            doc.add_text(f.kind, string(entry, "kind"));
            doc.add_text(f.group, string(entry, "group"));
            for tag in strings(entry, "tags") {
                doc.add_text(f.tags, tag);
            }
            doc.add_i64(f.date, entry.get("date").and_then(Value::as_i64).unwrap_or(0));
            let title = string(entry, "title");
            doc.add_text(f.title, title);
            doc.add_text(f.title_stem, title);
            let body = cut(string(entry, "body"), BODY_LIMIT);
            doc.add_text(f.body, body);
            doc.add_text(f.body_stem, body);
            doc.add_text(f.by, string(entry, "by"));
            if let Some(Value::Object(named)) = entry.get("fields") {
                let mut object = BTreeMap::new();
                let mut kept = serde_json::Map::new();
                for name in named.keys() {
                    if !field_name(name) {
                        return Err(format!("doc.field: {name}"));
                    }
                    let values = strings(&entry["fields"], name);
                    if values.is_empty() {
                        continue;
                    }
                    for one in &values {
                        doc.add_text(f.fields_text, one);
                    }
                    object.insert(
                        name.clone(),
                        OwnedValue::Array(values.iter().cloned().map(OwnedValue::Str).collect()),
                    );
                    kept.insert(name.clone(), Value::from(values));
                }
                if !object.is_empty() {
                    doc.add_object(f.fields, object);
                    doc.add_text(f.fields_kept, Value::Object(kept).to_string());
                }
            }
            if let Some(data) = entry.get("data") {
                doc.add_text(f.data, data.to_string());
            }
            writer.add_document(doc).map_err(err)?;
            count += 1;
        }
        Ok(json!({ "put": count }))
    }

    /// Removes entries by `ids`, or all of a `channel`, a `source`, or both together.
    pub fn delete(&self, request: &Value) -> Result<Value, String> {
        let f = &self.fields;
        let writer = self.writer.lock().unwrap();
        let ids = strings(request, "ids");
        for id in &ids {
            writer.delete_term(Term::from_field_text(f.id, id));
        }
        let mut all: Vec<(Occur, Box<dyn Query>)> = vec![];
        for (key, field) in [("channel", f.channel), ("source", f.source), ("kind", f.kind)] {
            let value = string(request, key);
            if !value.is_empty() {
                let term = Term::from_field_text(field, value);
                all.push((Occur::Must, Box::new(TermQuery::new(term, IndexRecordOption::Basic))));
            }
        }
        if !all.is_empty() {
            writer.delete_query(Box::new(BooleanQuery::new(all))).map_err(err)?;
        }
        Ok(json!({ "deleted": true }))
    }

    pub fn commit(&self) -> Result<Value, String> {
        let mut writer = self.writer.lock().unwrap();
        writer.commit().map_err(err)?;
        self.reader.reload().map_err(err)?;
        Ok(json!({ "docs": self.reader.searcher().num_docs() }))
    }

    pub fn clear(&self) -> Result<Value, String> {
        {
            let writer = self.writer.lock().unwrap();
            writer.delete_all_documents().map_err(err)?;
        }
        self.commit()
    }

    /// How many entries the index holds, in all and of each source.
    pub fn status(&self) -> Result<Value, String> {
        let searcher = self.reader.searcher();
        let aggs: tantivy::aggregation::agg_req::Aggregations = serde_json::from_value(json!({
            "source": { "terms": { "field": "source", "size": 100 } },
            "kind": { "terms": { "field": "kind", "size": 100 } },
        }))
        .map_err(err)?;
        let collector = tantivy::aggregation::AggregationCollector::from_aggs(aggs, Default::default());
        let (count, counted) = searcher.search(&AllQuery, &(Count, collector)).map_err(err)?;
        let counted = serde_json::to_value(counted).map_err(err)?;
        Ok(json!({
            "docs": count,
            "sources": crate::query::buckets(&counted, "source"),
            "kinds": crate::query::buckets(&counted, "kind"),
        }))
    }
}
