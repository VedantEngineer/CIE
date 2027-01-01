# Code Intelligence Engine (CIE)

CIE turns a source repository into a versioned graph of its code: which modules,
types, functions and tests exist, and how they relate. Every relationship carries
the evidence that supports it, so a guess is never presented as a fact.

> **Early development.** CIE can parse Rust projects, resolve their calls, link documents
> to code and search with basic quality. It has no API or command-line tool yet. See [Status](#status).

## Why

Text search finds a word. It cannot reliably tell you who calls a function, what
might break if you change it, which tests cover it, or how it looked in an earlier
version. CIE is being built to answer those questions for other programs, such as
coding agents and monitoring systems. It knows only about code, documents, versions
and evidence, and nothing about the programs that use it.

## How it works

1. **Read** a Git repository or local folder and record that exact version.
2. **Parse** the code into modules, types, functions and tests.
3. **Connect** them, for example "contains", "imports" and "calls".
4. **Grade** the evidence behind each connection.
5. **Store** everything, per version, in one SQLite file for each project.
6. **Answer** queries, where the caller sets the lowest grade it trusts.

### Evidence grades

| Grade | Meaning | Example |
|---|---|---|
| `Verified` | Resolved by a compiler-grade tool | A call resolved to one function |
| `Declared` | Written in a manifest or document | A dependency in `Cargo.toml` |
| `Structural` | Seen in the syntax | A type contains a method |
| `Inferred` | A guess | A test matched to code by name |

### Identity

An entity's ID comes from its project, kind and full name, for example
`walkdir::dent::DirEntry::<Clone>::clone`. Editing a function's body does not change
its ID. A separate content hash shows that the body changed. See
[RFC 0002](docs/rfc/0002-entity-identity.md).

## Status

| Phase | Scope | State |
|---|---|---|
| 0 | Data model, evidence rules, dependency checks | Done |
| 1 | Reading Git repositories and folders, versions, file storage | Done |
| 2 | Parsing Rust, storing the graph | Done |
| 3 | Calls, references, dependencies, test links, graph traversal | Done |
| 4 | Documents and search | Done |
| 5 | Incremental indexing, one SQLite file for each project | Built and measured, waiting for approval ([report](docs/phases/phase-5-report.md)) |
| 6 | HTTP API, worker and Rust SDK | Not started |
| 7–8 | Monitoring and coding-agent integrations | Not started |

### What works

- Reads Git repositories and local folders. Ignored, binary and secret-looking files
  are skipped, with the reason recorded.
- Extracts Rust modules, types, functions, trait methods and tests, including
  platform-specific (`#[cfg]`) variants.
- Extracts "contains" relationships, and imports between modules, also across files.
- Resolves calls, references, trait implementations and overrides with `rust-analyzer`,
  graded `Verified`. Calls it cannot resolve are kept as marked guesses.
- Reads dependencies from `Cargo.toml` and `Cargo.lock`, keeping the package, its resolved
  version and each declaration apart.
- Links tests to the code they appear to cover, graded `Inferred`.
- Follows relationships from any entity, for example to see what a change may affect,
  with limits on depth, size and time. It says when a limit left something out or
  when part of the project was not indexed, and returns guesses only on request.
- Reads Markdown, text files and documentation comments, and links them to the code they
  name.
- Searches code and documents by meaning with a small local model, or by words and names
  without one. It says why each result is included and answers only from the requested
  version. No code leaves the computer.
- Refuses to answer from an index made by an older, incompatible version of CIE.
- Stores contents, entities, relationships, evidence, words and vectors per version, in one
  file for each project. No database program is needed. Saving the same data twice adds
  nothing, and a second start answers at once.
- Follows an editor. It takes single changed files, saved or not, and refuses a change that
  was made for an older state, so nobody's work is lost. Stages run in the background after a
  short pause. Meanwhile the last finished version answers, and each answer says how old it is
  and what is still missing.
- Compares any two versions: which files, functions and relationships were added, removed,
  moved or changed. On request it also guesses renames, for example that `src/tests.rs` became
  `src/tests/old.rs`.
- Tells other programs what changed. After each save, an event names the functions that differ,
  and a reader who missed events notices it.
- Records which commit was deployed where, if a trusted reporter says so. A question can then be
  about the code that runs in production, and the last two deployments can be compared.
- Copies a project while it is in use, and restores a copy. A crash meanwhile leaves the old or
  the restored state, never half of one.
- Cleans up by itself, at the start and once a day. States that were only typed go, saved ones
  after 7 days, and commits only on request. A preview shows what would go. Whatever a question
  can need stays.
- Goes on after a crash. A stage that failed keeps its reason and is not repeated without need.
  Several programs can share a project; one runs the stages, and another takes over when it ends.
- Accepts a fact only from a component that the project permits to state it. `Verified` facts
  name who found them and who accepted them. A withdrawn permission works at once.
- Names each gap in an answer with its reason, for example a file that is too large or a
  broken `Cargo.toml`.
- Runs external indexers with time, memory, CPU and output limits.

### What does not work yet

- **A ready-to-run program.** The steps exist as Rust libraries; only the tests connect
  them so far.
- **API and SDK.** These crates are placeholders.
- **Languages other than Rust.**

### Known limits

- Accuracy has been measured on one small library only
  ([walkdir](https://github.com/BurntSushi/walkdir) 2.5.0). There, all 61 labelled
  entities and all 62 labelled calls for Linux, Windows and macOS were found, with no
  false ones, and the result was the same on a Windows and a Linux computer.
  This sample is too small to promise the same accuracy on other code.
  Guessed calls were right in about 4 of 10 cases, so queries leave them out by default. See the
  [Phase 3 report](docs/phases/phase-3-report.md).
- After a save in CIE's own code, names are right after about 0.7 seconds and calls after about
  40. `rust-analyzer` needs most of that, and up to 7 GB of memory. The largest real project
  tried is `tokio` with 156,000 lines. See the [Phase 5 report](docs/phases/phase-5-report.md).
- Search still misses a lot: for 27 labelled questions about walkdir, the first 10 results
  hold 64% of what is relevant with the embedding model, and about a third without it.
  The first index with the model is slow, 0.1 to 0.2 seconds for each piece of code. Adding related entities from the graph made results worse, so it is off by default. See the [Phase 4 report](docs/phases/phase-4-report.md).
- Calls are verified for Linux, Windows and macOS on x86-64, whichever of them CIE runs
  on. Code for other platforms gets guesses. CIE itself is tested on Linux by GitHub for
  every change, on Windows by hand, and not on macOS.
- Code generated by procedural macros or build scripts is partly missed. CIE never
  runs untrusted build code.
- Untrusted repositories should not be indexed on a shared server yet: the indexer
  has resource limits but no network isolation.

## Development

You need the Rust toolchain named in `rust-toolchain.toml` and a C compiler, which builds
SQLite. Without `rust-analyzer`, the accuracy tests are skipped; install it with `rustup component add rust-analyzer rust-src`.

```sh
cargo test --workspace
```

To try CIE on a Rust project, give the folder and, optionally, a function whose callers
you want to see:

```sh
cargo run --release -p cie-graph-integration --example index_project -- path/to/project my_crate::my_function
```

With `CIE_WATCH=1` it goes on and says, after each save, what changed and when names and calls
are up to date.

This compares two folders that hold an older and a newer state of a project:

```sh
cargo run --release -p cie-graph-integration --example compare_folders -- path/to/older path/to/newer
```

The index stays in `target/cie-data`, or in the folder that `CIE_DATA`
names, so a second start answers at once. `CIE_COPY=<file>` writes a copy of it, and
`CIE_RESTORE=<file>` puts a copy back. `CIE_CLEAN=preview` says what cleaning up would remove, and
`CIE_CLEAN=1` removes it.

To measure search with the embedding model, download `config.json`, `tokenizer.json` and
`model.safetensors` of
[bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5/tree/5c38ec7c405ec4b44b94cc5a9bb96e735b38267a)
into a folder, set `CIE_EMBEDDING_MODEL` to it, and run:

```sh
cargo test --release -p cie-graph-integration --test search_benchmark -- --nocapture
```

Every change must also pass:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo run -p depcheck -- --manifest-path Cargo.toml
cargo deny check
cargo audit
```

### Layout

| Path | Contents |
|---|---|
| `crates/cie-core` | Data model and IDs |
| `crates/cie-evidence` | Evidence grades and producer rules |
| `crates/cie-ingestion`, `cie-parsing`, `cie-semantic` | Reading, parsing and semantic indexing |
| `crates/cie-entities`, `cie-relationships` | Normalisation and validation |
| `crates/cie-graph` | Following relationships and finding names |
| `crates/cie-documents` | Documents and their links to code |
| `crates/cie-indexing`, `cie-retrieval` | Chunks, vectors and search |
| `crates/cie-sync` | The way from files to stored facts, also in the background |
| `adapters/sqlite-store` | The project file: all SQL and its migrations |
| `adapters/local-embeddings` | The local embedding model |
| `crates/cie-graph-integration` | Tests and an example that connect all parts |
| `crates/cie-sdk`, `apps` | Placeholders for later phases |
| `tools/depcheck` | Fails the build if a crate depends on a higher layer |
| `tests/benchmark` | Labelled projects used to measure accuracy |

### Documentation

- [Architecture](docs/architecture.md)
- [RFCs](docs/rfc)
- [Decision records](docs/decisions)
- [Phase reports](docs/phases)

## License

[MIT](LICENSE). The benchmark copy of walkdir keeps its own
[licence](tests/benchmark/walkdir/COPYING).
