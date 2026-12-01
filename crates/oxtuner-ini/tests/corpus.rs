//! Real-definition conformance over the read-only local corpus.
//!
//! The four definitions under `docs/sample/ini/` are third-party files that
//! ox-tuner never bundles (ADR-0006 decision 7), so this suite skips when they
//! are absent. Set `OXTUNER_INI_REQUIRED=1` to make a missing file a failure.
//!
//! Each file is compared against a snapshot of its diagnostics (code,
//! severity and count) and a few semantic facts that a parser regression would
//! change. The goal is semantic parity, not a count of parsed entries alone.

#![expect(
    clippy::print_stdout,
    reason = "the integration test prints a readable report for the developer running it"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use oxtuner_ini::{Definition, SettingsContext, Severity, parse_bytes};

/// One corpus file and the facts this suite pins.
struct Corpus {
    /// File name under `docs/sample/ini/`.
    file: &'static str,
    /// Expected signature prefix.
    signature_prefix: &'static str,
    /// Expected page count.
    pages: usize,
    /// Expected `iniSpecVersion`, when the file declares one.
    spec_version: Option<f64>,
}

const CORPUS: &[Corpus] = &[
    Corpus {
        file: "speeduino-202501.7.ini",
        signature_prefix: "speeduino",
        pages: 15,
        spec_version: Some(3.78),
    },
    Corpus {
        file: "rusEFI-alphax-8chan.ini",
        signature_prefix: "rusEFI",
        pages: 5,
        spec_version: None,
    },
    Corpus {
        file: "fome_atlas.ini",
        signature_prefix: "rusEFI (FOME)",
        pages: 1,
        spec_version: None,
    },
    Corpus {
        file: "fome_proteus_h7.ini",
        signature_prefix: "rusEFI (FOME)",
        pages: 1,
        spec_version: None,
    },
];

fn corpus_path(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/sample/ini")
        .join(file)
}

fn read(name: &str) -> Option<(String, Vec<u8>)> {
    let path = corpus_path(name);
    let Ok(bytes) = std::fs::read(&path) else {
        let required = std::env::var_os("OXTUNER_INI_REQUIRED").is_some_and(|value| value == "1");
        assert!(
            !required,
            "OXTUNER_INI_REQUIRED=1 but `{}` is unreadable; provide the reference definitions \
             (see docs/development/ini/real-ini-fixtures.md) or unset the variable",
            path.display()
        );
        return None;
    };
    Some((path.display().to_string(), bytes))
}

/// The diagnostics as `severity|code|count`, sorted, so a changed message does
/// not churn the snapshot while a new or missing code does.
fn diagnostic_report(definition: &Definition) -> String {
    let mut counts: BTreeMap<(&str, Severity), usize> = BTreeMap::new();
    for diagnostic in &definition.diagnostics {
        *counts
            .entry((diagnostic.code.as_ref(), diagnostic.severity))
            .or_default() += 1;
    }

    let mut lines: Vec<String> = counts
        .into_iter()
        .map(|((code, severity), count)| format!("{}|{code}|{count}", severity.as_str()))
        .collect();
    lines.sort();
    lines.join("\n")
}

fn report(name: &str, definition: &Definition) -> String {
    let mut lines = vec![
        format!("signature|{}", definition.signature),
        format!("signature_section|{}", definition.signature_section),
        format!("spec|{:?}", definition.spec_version),
        format!("endianness|{}", definition.endianness),
        format!("pages|{}", definition.pages.len()),
        format!(
            "page_geometry|{}",
            definition
                .pages
                .iter()
                .map(|page| format!("{}:{}:{}", page.number, page.size, page.start_offset))
                .collect::<Vec<_>>()
                .join(",")
        ),
        format!("constants|{}", definition.constants.len()),
        format!("pc_variables|{}", definition.pc_variables.len()),
        format!("channels|{}", definition.channels.len()),
        format!("tables|{}", definition.tables.len()),
        format!("curves|{}", definition.curves.len()),
        format!("gauges|{}", definition.gauges.len()),
        format!("dialogs|{}", definition.dialogs.len()),
        format!("coverage|{:.2}", definition.coverage.percent()),
        format!("diagnostics|{}", definition.diagnostics.len()),
    ];
    lines.push(diagnostic_report(definition));

    println!("\n== {name} ==");
    for line in &lines {
        println!("{line}");
    }

    lines.join("\n")
}

#[test]
fn the_sample_corpus_parses_with_semantic_parity() {
    let mut checked = 0;

    for corpus in CORPUS {
        let Some((path, bytes)) = read(corpus.file) else {
            println!("skipped: no local `{}`", corpus.file);
            continue;
        };
        checked += 1;

        let definition = parse_bytes(&bytes, &SettingsContext::new())
            .unwrap_or_else(|error| panic!("{path}: {error}"));

        let report = report(corpus.file, &definition);

        assert!(
            definition.signature.starts_with(corpus.signature_prefix),
            "{}: signature {:?}",
            corpus.file,
            definition.signature
        );
        assert_eq!(
            definition.pages.len(),
            corpus.pages,
            "{}: page count",
            corpus.file
        );
        assert_eq!(
            definition.spec_version, corpus.spec_version,
            "{}: iniSpecVersion",
            corpus.file
        );
        assert!(
            !definition.diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == Severity::Error && diagnostic.code != "non-utf8"
            }),
            "{}: unexpected errors: {:?}",
            corpus.file,
            definition
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == Severity::Error)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );

        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden/corpus")
            .join(format!("{}.txt", corpus.file));

        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::create_dir_all(golden.parent().expect("golden dir"))
                .expect("create golden dir");
            std::fs::write(&golden, report).expect("write golden");
            continue;
        }

        let expected = std::fs::read_to_string(&golden).unwrap_or_else(|error| {
            panic!(
                "{}: {error}\nrun `UPDATE_GOLDEN=1 cargo nextest run -p oxtuner-ini --test corpus`",
                golden.display()
            )
        });
        assert_eq!(
            expected.replace("\r\n", "\n"),
            report.replace("\r\n", "\n"),
            "{}: the parsed model changed",
            corpus.file
        );
    }

    // A present sample directory with nothing readable means the paths or the
    // files broke, not that this machine has no fixtures.
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/sample/ini");
    assert!(
        !directory.is_dir() || checked > 0,
        "`{}` exists but no corpus file could be read",
        directory.display()
    );
}
