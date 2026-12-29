# Logseam

Logseam collects log events and finds them again in milliseconds. It is one program with everything in it: a compressed, columnar storage engine, a small query language, an HTTP API and a search console. There is no database and no search library underneath.

![The console: payment events of six hours, with two incidents, response times by region, and a table](docs/console.jpg)

## Stack

- Rust (edition 2024), no `unsafe` code
- Engine: standard library threads, plus `lz4_flex`, `crc32fast` and `memchr`
- Server: Axum 0.8 + Tokio, clap
- Console: plain HTML, CSS and JavaScript modules, compiled into the program. No build step, no packages
- Tests: property tests with proptest, crash tests, `tower::ServiceExt::oneshot` for the API

## Features

- **Any JSON.** One object per line. There is no schema: every field can be searched, nested ones as `http.status`
- **A query language** for filters and tables, which points at mistakes: *There is no cuont. Did you mean count?*
- **A console** with
  - events over time by level; drag across the chart to zoom in
  - fields and their most frequent values, which filter with a click
  - tables, with the five largest groups drawn over time
  - a live view of new events
  - every view in the address, so it can be shared
  - light and dark, for desk and phone, and usable with the keyboard
- **Safe on disk.** The server says "stored" only after the disk has the events. After a crash, everything that was confirmed is still there
- **A demo shop** that logs what its customers do, and whose payments break every three hours

## Query language

| Query | Finds |
|---|---|
| `timeout` | The message contains this, in upper or lower case |
| `"timed out"` | The same, with spaces |
| `status >= 500` | Also `=` `!=` `<` `<=` `>` |
| `route ~ product` | The field contains this |
| `has order` | The event has this field |
| `level = error and not (service = mailer or service = search)` | Conditions together |
| `level = error \| count by service, region` | A table |
| `has route \| p95(duration_ms), avg(duration_ms), count by route \| limit 5` | Also `sum`, `min`, `max`, and `p1` to `p99` |

## Speed

Measured with `cargo run --release --example speed` on a Core i7-14700: 5.6 million events of the demo shop, in 256 MB on disk instead of 1153 MB as JSON. Each time is the median of 21 runs, inside the engine, without HTTP.

| Query | Time | Matches | Blocks skipped |
|---|---:|---:|---:|
| everything | 5.9 ms | 5,592,855 | 0 of 683 |
| `level = error` | 8.0 ms | 36,164 | 56 |
| `service = payments and duration_ms > 2000` | 3.7 ms | 35,218 | 566 |
| `"timed out"` | 6.0 ms | 11,015 | 567 |
| `footer` | 26.9 ms | 1,562 | 67 |
| `trace = 0123456789abcdef` (not there) | 1.0 ms | 0 | 683 |
| `\| count, p95(duration_ms) by service` | 46.9 ms | 5,592,855 | 0 |

These are made-up events, so yours will compress and search differently. Repeated runs vary by about a third.

## How it works

```
POST /api/events ──► write-ahead log ──► newest events ──► block of 8192 rows ──► segment file
                     (checksums, fsync)   (in memory)       (one column per field)

GET /api/search ──► parse ──► for each block, on all cores:
                               1. can it match at all?   time span, min/max, dictionary, Bloom filter
                               2. which rows match?      one bitmap per condition, combined with and/or/not
                               3. count, group, sum      partial results, merged at the end
```

- **Columns.** A block keeps each field on its own. Texts with few different values become a dictionary with bit-packed codes; other texts are compressed with LZ4. Whole numbers are stored as bit-packed distances from the smallest.
- **Skipping.** Each compressed text column has a Bloom filter of its trigrams (groups of three letters), so a block can usually tell that it doesn't contain a word without being unpacked.
- **Recovery.** Every batch in the write-ahead log has a checksum. An unfinished batch at the end is cut off at the next start. A segment file is written under another name first and renamed when complete.
- **Percentiles** come from a sketch with buckets that grow by about 1%, so partial results can be merged.

## Project layout

```
engine/            The storage and search engine. Knows nothing about HTTP
  src/store.rs       Appending, sealing blocks, recovery, snapshots for readers
  src/files.rs       Write-ahead log and segment files
  src/block.rs       A block of events; column.rs, bits.rs and bloom.rs are its parts
  src/query/         Lexer, parser and the parsed query
  src/scan.rs        From a filter to the matching rows
  src/search.rs      Histogram, newest events, tables and field summaries
  tests/             The engine against a plain loop; crashes and damaged files
src/               The server: API, ingestion, live view and the demo shop
assets/            The console
examples/speed.rs  The measurements above
tests/api.rs       The HTTP API
```

## Requirements

- Rust 1.89 or newer
- On Windows with the `x86_64-pc-windows-gnu` toolchain, a MinGW-w64 toolchain on `PATH`; MSVC needs nothing extra

## Run

```bash
cargo run --release -- --demo
```

Open http://localhost:3000. The demo starts with twelve hours of history, about 670,000 events, and the last incident began an hour ago. Try *Errors by region*, click the worst region, open an event and choose *Show whole trace*.

Without `--demo`, it starts empty:

| Option | Default | |
|---|---|---|
| `--data` | `data` | The folder for the events |
| `--port` | `3000` | Or the environment variable `PORT` |
| `--host` | `127.0.0.1` | The address to listen on |
| `--keep` | | Delete events that are older than this many hours, file by file |

## Sending events

```bash
curl localhost:3000/api/events -H 'Content-Type: application/x-ndjson' --data-binary @app.log
```

```json
{"stored": 2, "refused": 1, "problems": [{"line": 3, "reason": "not a JSON object"}]}
```

The time is read from `time`, `timestamp`, `ts` or `@timestamp`, as RFC 3339 or as seconds or milliseconds since 1970. Without one, it is now. A line that can't be read doesn't stop the others.

## API

| Method | Path | |
|---|---|---|
| POST | `/api/events` | Add events, up to 16 MB at once |
| GET | `/api/search` | `q`, `from`, `to` and `events` (100, at most 1000): histogram, newest events, table |
| GET | `/api/fields` | `q`, `from`, `to`: the fields of the matching events and their values |
| GET | `/api/live` | `q`: new matching events as server-sent events |
| GET | `/api/stats` | Number of events, size and time span |
| GET | `/health` | |

Errors are Problem Details (RFC 9457). For a mistake in a query, `start` and `end` say where it is. [requests.http](requests.http) has an example of each request.

## Tests

```bash
cargo test --workspace
```

The most important one makes up random events, queries and block sizes, and compares every answer of the engine with that of a simple loop over all events. Others cut the log off after every single byte, damage files, and check what is left after a restart.

## Limits

- There is no login and no encryption. It listens on this computer only, unless you change `--host`; put it behind a proxy that has both.
- Compressed blocks stay in memory, so it needs about as much of it as the events take on disk.
- One program per folder, on one computer. There are no copies of the data.
- Upper and lower case are treated as the same for the letters A to Z only.
- Percentiles can be off by about 1%.

## License

MIT, see [LICENSE](LICENSE). The IBM Plex fonts in `assets/` are under the [SIL Open Font License](assets/plex-LICENSE.txt).
