# oxtuner-ini

Parser and typed model for user-supplied ECU definition files.

The parser transforms definition bytes into a frozen `Definition` used by the
protocol, tune, simulator, and project crates. It is hand-written and has no
parser-generator dependency. Preprocessing, parsing, and validation are
separate stages so source locations and non-fatal diagnostics remain
available.

## Parse pipeline

```mermaid
flowchart LR
    bytes[definition bytes] --> decode[source decoding]
    decode --> preprocess[preprocess directives and includes]
    preprocess --> parse[parse ordered sections]
    parse --> finalize[resolve and validate]
    finalize --> definition[frozen Definition + diagnostics]
```

1. `source` decodes bytes and handles a leading BOM.
2. `preprocess` resolves conditionals, definitions, settings, and
   caller-provided includes. An include name resolves from the caller's base
   directory, never from the including file's directory.
3. `parser` dispatches section entries into typed models while preserving
   source and document order.
4. Finalization resolves references and expressions and validates signatures,
   pages, and supported specification versions. A validation diagnostic names
   the file and local line of the entry it came from, including an entry that
   arrived through an include.

Structural problems return `IniError`. Recoverable entry-level problems are
stored as bounded `Diagnostic` values on the resulting definition. Unmodeled
sections remain available as unsupported data rather than being treated as
parse failures.

## Public types and ownership

Every parse entry point returns an owned `Definition`; no parsed value borrows
from the input text, so a definition can outlive its source and be shared
between threads through `Arc`. The caller owns the text and supplies both the
`SettingsContext` (`#if` feature flags) and, when needed, the `#include`
resolver.

`Definition` derives `Serialize`/`Deserialize` and is the only cached product.
`PARSER_VERSION` is its pinned cache key; derived caches are disposable, so a
parser change deletes the cache folder instead of adding a version gate.
`Arc<[BitOption]>` shares option tables between entries, and
`Number::Expression` keeps a presentation value symbolic when it cannot be
folded exactly. Neither borrows from the source.

Diagnostics are owned values bounded by `MAX_DIAGNOSTICS`. A recoverable problem
carries the source file and line when they are known; a structural failure is
an `IniError`. Unknown sections stay in `Definition::unsupported` as data.

## Where to look

`src/source.rs`, `src/preprocess.rs`, and `src/settings.rs` cover the first two
stages. Section parsing and final checks are in `src/parser/`; the resulting
types are in `src/model/`. Command templates and expression handling live in
`src/fields.rs`, `src/expr.rs`, and `src/builtins.rs`.

Start with `parse_str` for text or `parse_bytes` for raw input.
`parse_str_with_includes` and `parse_str_with_source` expose include
resolution and source tracking.

Golden fixtures and property tests are in `tests/`. Run them with
`cargo nextest run -p oxtuner-ini`; `cargo bench -p oxtuner-ini` runs the parse
benchmark. Additional fuzz targets are documented in
[`fuzz/README.md`](./fuzz/README.md). Do not add real definition files to the
repository.

`tests/corpus.rs` compares the four read-only definitions under
`docs/sample/ini/` against a snapshot of their diagnostics and semantic facts
(signature, page count, page geometry, coverage). It skips when those local
files are absent; set `OXTUNER_INI_REQUIRED=1` to make a missing file a failure.
`tests/real_ini.rs` keeps the pinned Speeduino and rusEFI assertions.

Two recovery rules keep a malformed entry from looking usable:

- Positional page lists (`pageSize`, `parameterStartOffset`) keep one slot per
  written position, so an unreadable value never shifts a later page.
- `nextOffset` resolves only when the previous address and its byte size are
  known; `lastOffset` needs the previous address. An entry with no known
  address breaks both derived offsets instead of reusing an older address.

`oxtuner-protocol`, `oxtuner-tune`, `oxtuner-sim`, and `oxtuner-project`
consume this crate's models. `PARSER_VERSION` is a pinned cache key; discard
stale derived caches rather than adding version-gated migrations.
