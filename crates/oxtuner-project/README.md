# oxtuner-project

Project folders, tune files and the parsed definition that ties them together.

The crate opens TunerStudio-shaped projects and standalone `.msq` files, caches
parsed definitions, checks compatibility, loads values into a frozen tune layout
and writes files back atomically. `oxtuner-core` owns lifecycle and safety
decisions; this crate owns the filesystem shape and interpretation of the data.

`Project` and `PreparedProject` hold the parsed definition in an `Arc`, and
`shared_definition()` hands out a cheap handle. A connection passes that handle
to its I/O plan, so building a protocol reuses the parse instead of copying the
whole definition.

## Include search

`#include` names are root-relative: a fragment never resolves next to the
include that mentioned it. The first matching base wins.

```mermaid
flowchart LR
  request["include name"] --> primary["primary directory"]
  primary -->|miss| fallback["sibling inc/"]
  fallback -->|miss| diagnostic["include-not-found"]
```

- An opened project folder searches `projectCfg/`, then `<project>/inc/`.
- A definition picked by path searches its directory, then that directory's
  `inc/`.
- Creation uses the same pair beside the picked file and copies every resolved
  include into the new project's `inc/` under its normalized written name. Only
  includes reached under the chosen settings are copied: a fragment behind an
  inactive `#if` branch is not present in the created project.

No install-wide folder is searched. Definitions are user-supplied and the
project ships no bundled fragments. A symlink that leaves a search base is
refused, and an unresolved name is a diagnostic rather than a guess. Symlinked
aliases are covered by Unix tests; the equivalent Windows setup needs developer
mode or elevated privileges and is left to manual verification.

The cache key hashes the ordered base list. The cache header then fingerprints
each resolved include's winning base, normalized name, canonical identity and
content hash, so editing, moving or retargeting an include is a cache miss. One
key keeps its newest few include variants, so switching an include file back to
a previous content hits instead of re-parsing. Option tables are interned by
content, so a table the parser shared, or two separately allocated tables with
the same labels, are stored once.
Existing cache envelopes miss and rebuild; `CACHE_FORMAT_VERSION` stays pinned
and derived caches remain disposable: delete the cache folder instead of bumping
a format version.

## Checks

Run `cargo nextest run -p oxtuner-project` for unit and integration tests, and
`cargo bench -p oxtuner-project` for the project-open and cache benchmarks.
Tests use temporary directories and synthetic files; real vendor projects stay
outside the repository.
