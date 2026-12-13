# bzns-search

A full-text index behind a line protocol, built on [Tantivy](https://github.com/quickwit-oss/tantivy).
It is the engine of the bzns plugin `search`, and knows nothing of bzns: entries go in, queries
come back ranked, with a snippet and counts.

The index is a cache of what its caller holds elsewhere. It can be dropped and built again at
any time, and an index written by another schema version is dropped at start.

## Run

```sh
bzns-search --index <folder>     # serves the index in that folder until its input closes
bzns-search --version
```

One JSON object per line on the standard input, one answer per line on the standard output.
Every request carries an `id`, and its answer carries the same. Answers to queries may come in
another order than they were asked, since queries run beside the writes. An answer with `error`
says what was wrong with the request.

The first line written is `{"ready":true,"fresh":<bool>,"schema":<n>,"version":"…"}`; `fresh`
says that the index starts empty (a new folder, or a schema of another version).

## Entries

| Field | |
|---|---|
| `id` | the entry's name, unique in the index; a `put` of the same `id` takes its place |
| `source` | who wrote it (`email`, `chat`) |
| `channel` | where it lies; what a query's `channels` and `not_channels` name |
| `kind` | what it is (`mail`, `message`) |
| `group` | entries that belong together and that a caller may fold into one hit, or empty |
| `title`, `body` | its text; `body` is kept up to 400,000 bytes |
| `by` | who wrote or made it: a name, an address |
| `date` | seconds since 1970 |
| `fields` | further texts to find it by, under names the source chooses: `{"to": ["…"], "assignee": "…"}`, each a text or a list of texts. A name is a lowercase letter followed by lowercase letters, digits, `_` and `-`, at most 40 characters |
| `tags` | exact words to filter by (`unread`, `attachment`), a list |
| `data` | any JSON, given back with a hit as it was |

`title`, `body`, `by` and every named field are searched as written (lower case, without
diacritics); `title` and `body` also by their German stem. The index knows no source's fields
by name: what a mail calls `to` and a card calls `assignee` are named fields alike.

## Requests

```json
{"id":1,"op":"put","docs":[{"id":"…","source":"…","channel":"…","kind":"…","title":"…","body":"…","date":0}]}
{"id":2,"op":"delete","ids":["…"]}
{"id":3,"op":"delete","channel":"…","source":"…","kind":"…"}
{"id":4,"op":"commit"}
{"id":5,"op":"status"}
{"id":6,"op":"clear"}
{"id":7,"op":"query","clauses":[{"text":"rechnung oktober"}],"now":1797000000}
```

- `put` and `delete` take effect with the next `commit`; a `delete` by `channel`, `source` and
  `kind` removes what matches all of those named. `commit` answers `{"docs":n}`.
- `status` answers `{"docs":n,"sources":{…},"kinds":{…}}`, `clear` empties the index.

### Query

| Field | |
|---|---|
| `clauses` | a list of `{text, field?, phrase?, not?}`; every word of every clause must be found. `field` is `any` (default: title, body, `by` and every named field), `title`, `body`, `by`, or the name of a named field; `phrase` asks for the words in this order; `not` leaves out what matches |
| `prefix` | the last word of the last clause is still being typed: it also matches as a beginning |
| `fuzzy` | words of five letters and more also match with one letter changed (default `true`) |
| `sources`, `kinds`, `channels` | only entries of one of these |
| `not_channels` | no entry of these |
| `tags`, `not_tags` | only entries with all of these, none with any of those |
| `after`, `before` | only entries from `after` (included) to `before` (excluded), seconds |
| `sort` | `relevance` (default) or `date`, the newest first |
| `recency`, `now` | how much a new entry gains over an old one of the same score (default 0.5, half of it after 180 days), counted from `now` |
| `limit`, `offset` | the page: at most 200 hits, 20 by default |
| `piece` | `start`: a hit's piece of text is the body's beginning, as a list of mails shows a mail, with what was found in it marked; without it the piece stands around what was found |
| `facets` | also count the hits of each kind and channel, without the query's own `kinds` and `channels` |

The answer: `{"total":n,"hits":[…],"kinds":{…},"channels":{…}}`. A hit holds the entry's fields
but its `body`, its `score`, `titleMarks` and `snippet: {text, marks}`: a piece of the body
around what was found, where the most of it stands together, or the body's beginning when
nothing of it was. A word counts as found the way the query finds it: as written, by its stem,
as a beginning while it is typed, and with one letter changed. Marks are `[start, end]` pairs in UTF-16 units of the text they belong to.

Without a clause a query lists what its conditions leave, the newest first.

## Build

```sh
cargo build --release
cargo test
```

## License

No license has been chosen yet: until a license file is in this repository, the source is here
to be read, and all rights are reserved. What the program is built from is in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
