use std::fmt::Write as _;
use std::sync::Arc;

use super::*;
use oxtuner_ini::{SettingsContext, parse_str};

#[test]
fn a_number_inside_a_text_field_flags_the_page() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
note = string, ASCII, 8
inside = scalar, U08, 4, \"x\", 1, 0
outside = scalar, U08, 12, \"x\", 1, 0
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(
        layout.page_has_text_overlap(IniPage::FIRST),
        "the scalar at 4 sits inside the eight text bytes"
    );
}

#[test]
fn a_text_field_beside_a_number_is_not_an_overlap() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
note = string, ASCII, 8
after = scalar, U08, 8, \"x\", 1, 0
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(!layout.page_has_text_overlap(IniPage::FIRST));
}

#[test]
fn overlapping_numeric_constants_are_reported_and_refuse_the_page() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
wide = array, U08, 0, [4]
straddle = array, U08, 2, [4]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let wide = layout.index("wide").expect("wide is declared");
    let straddle = layout.index("straddle").expect("straddle is declared");

    assert!(layout.page_has_ambiguous_overlap(IniPage::FIRST));
    assert!(layout.is_ambiguous_at(wide));
    assert!(layout.is_ambiguous_at(straddle));
    assert!(!layout.is_alias_at(wide), "neither range covers the other");
    assert!(!layout.is_alias_at(straddle));
    assert!(
        layout.issues().iter().any(|issue| {
            issue.kind == LayoutIssueKind::AmbiguousOverlap && issue.name.as_deref() == Some("wide")
        }),
        "the overlap names the variable: {:?}",
        layout.issues()
    );
}

#[test]
fn overlapping_views_do_not_freeze_their_page() {
    // Two views of one owner share bytes with each other but neither is
    // ever written, so the pair cannot make the page unsafe.
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
owner = array, U08, 0, [10]
left = array, U08, 4, [3]
right = array, U08, 6, [3]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(layout.is_alias("left"));
    assert!(layout.is_alias("right"));
    assert!(
        !layout.page_has_ambiguous_overlap(IniPage::FIRST),
        "a view is never sent, so its pair is not a write hazard: {:?}",
        layout.issues()
    );
}

#[test]
fn many_overlapping_pairs_report_a_bounded_list() {
    let mut text = String::from(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 32
page = 1
",
    );
    for start in 0..20 {
        text.write_str(&format!("cell_{start} = array, U08, {start}, [4]\n"))
            .expect("the test string is writable");
    }
    let definition = parse_str(&text, &SettingsContext::new()).expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    let listed = layout
        .issues()
        .iter()
        .filter(|issue| issue.kind == LayoutIssueKind::AmbiguousOverlap)
        .count();
    assert_eq!(
        listed,
        MAX_OVERLAP_ISSUES + 1,
        "the pairs stop at the cap and one summary line follows"
    );
    assert!(
        layout
            .issues()
            .iter()
            .any(|issue| issue.message.contains("more overlapping")),
        "the summary counts what it did not list"
    );
    assert!(layout.page_has_ambiguous_overlap(IniPage::FIRST));

    let (names, total) = layout.ambiguous_names(IniPage::FIRST);
    assert_eq!(names.len(), MAX_OVERLAP_ISSUES, "the list is bounded");
    assert_eq!(total, 20, "the count still reports every ambiguous cell");
}

const VIEWS_DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
data = array, U08, 0, [4]
tail = array, U08, 2, [2]
"#;

#[test]
fn derive_views_maps_each_element_to_its_owner_cell() {
    let definition = parse_str(VIEWS_DEFINITION, &SettingsContext::new()).expect("parses");
    let layout = Arc::new(TuneLayout::build(&definition, &|_| None));
    let mut tune = Tune::new(Arc::clone(&layout));
    for (index, value) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
        tune.set_image_raw("data", index, value)
            .expect("the owner takes a value");
    }

    layout
        .derive_views(IniPage::FIRST, &mut tune, &[])
        .expect("views derive");

    assert_eq!(tune.raw_at("tail", 0).expect("the view reads"), 3.0);
    assert_eq!(tune.raw_at("tail", 1).expect("the view reads"), 4.0);
}

#[test]
fn a_carried_view_keeps_the_files_value_only_without_its_owner() {
    let definition = parse_str(VIEWS_DEFINITION, &SettingsContext::new()).expect("parses");
    let layout = Arc::new(TuneLayout::build(&definition, &|_| None));
    let mut tune = Tune::new(Arc::clone(&layout));
    for (index, value) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
        tune.set_image_raw("data", index, value)
            .expect("the owner takes a value");
    }
    tune.set_image_raw("tail", 0, 9.0)
        .expect("the view takes a value");
    tune.set_image_raw("tail", 1, 9.0)
        .expect("the view takes a value");

    layout
        .derive_views(IniPage::FIRST, &mut tune, &["tail".to_owned()])
        .expect("views derive");
    assert_eq!(
        tune.raw_at("tail", 0).expect("the view reads"),
        9.0,
        "the file wrote the view alone, so its value stands"
    );

    // With the owner carried too, the owner owns the bytes and the view
    // follows, exactly as a writable page does.
    layout
        .derive_views(
            IniPage::FIRST,
            &mut tune,
            &["data".to_owned(), "tail".to_owned()],
        )
        .expect("views derive");
    assert_eq!(tune.raw_at("tail", 0).expect("the view reads"), 3.0);
    assert_eq!(tune.raw_at("tail", 1).expect("the view reads"), 4.0);
}

#[test]
fn derive_views_refuses_a_tune_from_another_layout() {
    let first = parse_str(VIEWS_DEFINITION, &SettingsContext::new()).expect("parses");
    let second = parse_str(VIEWS_DEFINITION, &SettingsContext::new()).expect("parses");
    let layout = TuneLayout::build(&first, &|_| None);
    let other = Arc::new(TuneLayout::build(&second, &|_| None));
    let mut tune = Tune::new(other);

    assert!(matches!(
        layout.derive_views(IniPage::FIRST, &mut tune, &[]),
        Err(TuneError::LayoutMismatch)
    ));
}

#[test]
fn a_bit_word_straddling_a_neighbor_is_ambiguous() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
value = array, U08, 2, [4]
flag = bits, U16, 1, [0:1]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(
        layout.page_has_ambiguous_overlap(IniPage::FIRST),
        "the bit word covers bytes 1..3 and the array 2..6: {:?}",
        layout.issues()
    );
}

#[test]
fn bit_fields_sharing_a_word_are_not_ambiguous() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
status = scalar, U08, 4, \"bits\", 1, 0
fan = bits, U08, 4, [0:1]
launch = bits, U08, 4, [2:3]
wide = scalar, U16, 6, \"x\", 1, 0
flag = bits, U16, 6, [3:3]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(
        !layout.page_has_ambiguous_overlap(IniPage::FIRST),
        "the codec merges these fields: {:?}",
        layout.issues()
    );
    assert!(!layout.is_alias("fan"), "a partial bit field is a control");
}

#[test]
fn bit_fields_sharing_a_bit_are_a_merge_not_a_conflict() {
    // A real definition may leave an unused field overlapping a live one on
    // the same byte. The codec merges both in declaration order, so the
    // pair has a defined outcome.
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
unused = bits, U08, 0, [0:2]
selector = bits, U08, 0, [2:3]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(
        !layout.page_has_ambiguous_overlap(IniPage::FIRST),
        "shared bits merge in declaration order: {:?}",
        layout.issues()
    );
}

const PEERS: &str = "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
first = scalar, U08, 0, \"x\", 1, 0
second = scalar, U08, 0, \"x\", 1, 0
";

fn peers() -> (Arc<TuneLayout>, Tune) {
    let definition = parse_str(PEERS, &SettingsContext::new()).expect("parses");
    let layout = Arc::new(TuneLayout::build(&definition, &|_| None));
    let tune = Tune::new(Arc::clone(&layout));

    (layout, tune)
}

#[test]
fn peers_over_the_same_byte_that_disagree_are_reported() {
    let (layout, mut tune) = peers();
    tune.set_image_raw("first", 0, 100.0)
        .expect("the first takes a value");
    tune.set_image_raw("second", 0, 200.0)
        .expect("the second takes a value");

    assert_eq!(
        layout.value_conflicts(IniPage::FIRST, &tune),
        vec![ValueConflict {
            page: IniPage::FIRST,
            first: "first".to_owned(),
            second: "second".to_owned(),
            start: 0,
            end: 1,
        }],
        "one byte cannot hold both values"
    );
}

#[test]
fn peers_over_the_same_byte_that_agree_are_left_alone() {
    let (layout, mut tune) = peers();
    tune.set_image_raw("first", 0, 100.0)
        .expect("the first takes a value");
    tune.set_image_raw("second", 0, 100.0)
        .expect("the second takes a value");

    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "the two scalars say the same thing about their byte"
    );

    // What the wire stores is what counts, so two raws that round to the
    // same byte are one value, not a disagreement.
    tune.set_image_raw("second", 0, 100.4)
        .expect("the second takes a value");
    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "100.4 stores as the same byte as 100.0"
    );
}

const PEER_ARRAYS: &str = "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
first = array, U08, 0, [4], \"x\", 1, 0, 0, 255, 0
second = array, U08, 0, [4], \"x\", 1, 0, 0, 255, 0
";

#[test]
fn peers_over_the_same_bytes_compare_every_cell() {
    let definition = parse_str(PEER_ARRAYS, &SettingsContext::new()).expect("parses");
    let layout = Arc::new(TuneLayout::build(&definition, &|_| None));
    let mut tune = Tune::new(Arc::clone(&layout));
    for (index, value) in [1.0, 2.0, 3.0, 4.0].into_iter().enumerate() {
        tune.set_image_raw("first", index, value)
            .expect("the first takes a value");
        tune.set_image_raw("second", index, value)
            .expect("the second takes a value");
    }

    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "two identical arrays agree cell for cell"
    );

    // One cell out of four is enough: the bytes cannot carry both arrays.
    tune.set_image_raw("second", 2, 9.0)
        .expect("the second takes a value");
    assert_eq!(
        layout.value_conflicts(IniPage::FIRST, &tune),
        vec![ValueConflict {
            page: IniPage::FIRST,
            first: "first".to_owned(),
            second: "second".to_owned(),
            start: 0,
            end: 4,
        }]
    );
}

const SPLIT_WORD: &str = "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
low = bits, U08, 0, [0:3]
high = bits, U08, 0, [4:7]
";

#[test]
fn bit_fields_that_split_a_word_never_conflict() {
    let definition = parse_str(SPLIT_WORD, &SettingsContext::new()).expect("parses");
    let layout = Arc::new(TuneLayout::build(&definition, &|_| None));
    let mut tune = Tune::new(Arc::clone(&layout));
    tune.set_image_raw("low", 0, 5.0).expect("takes a value");
    tune.set_image_raw("high", 0, 9.0).expect("takes a value");

    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "no bit belongs to both fields"
    );
}

#[test]
fn bit_fields_that_share_a_bit_must_agree_about_it() {
    // `[0:2]` and `[2:3]` both own bit 2, which is legal as long as both
    // say the same thing about it.
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
unused = bits, U08, 0, [0:2]
selector = bits, U08, 0, [2:3]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = Arc::new(TuneLayout::build(&definition, &|_| None));
    let mut tune = Tune::new(Arc::clone(&layout));

    tune.set_image_raw("unused", 0, 5.0).expect("takes a value");
    tune.set_image_raw("selector", 0, 1.0)
        .expect("takes a value");
    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "both read bit 2 as set"
    );

    // `selector = 2` places its one at bit 3 and leaves bit 2 clear, which
    // is not what `unused = 5` says about that bit.
    tune.set_image_raw("selector", 0, 2.0)
        .expect("takes a value");
    assert_eq!(
        layout.value_conflicts(IniPage::FIRST, &tune),
        vec![ValueConflict {
            page: IniPage::FIRST,
            first: "unused".to_owned(),
            second: "selector".to_owned(),
            start: 0,
            end: 1,
        }],
        "bit 2 cannot be both set and clear"
    );
}

#[test]
fn a_bit_field_and_the_word_it_sits_in_must_agree() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
status = scalar, U08, 4, \"bits\", 1, 0
fan = bits, U08, 4, [0:1]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let mut tune = Tune::new(Arc::new(TuneLayout::build(&definition, &|_| None)));

    // 0b1010_0101 holds 1 in bits 0..1, so the field agrees with it.
    tune.set_image_raw("status", 0, 165.0)
        .expect("takes a value");
    tune.set_image_raw("fan", 0, 1.0).expect("takes a value");
    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "the field reads the bits the word already carries"
    );

    tune.set_image_raw("fan", 0, 2.0).expect("takes a value");
    assert_eq!(
        layout.value_conflicts(IniPage::FIRST, &tune),
        vec![ValueConflict {
            page: IniPage::FIRST,
            first: "status".to_owned(),
            second: "fan".to_owned(),
            start: 4,
            end: 5,
        }],
        "the word says 1 where the field says 2"
    );
}

#[test]
fn a_view_follows_its_owner_and_never_conflicts_with_it() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
data = array, U08, 0, [4], \"\", 1, 0, 0, 255, 0
data0 = bits, U08, 0, [0:7]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let mut tune = Tune::new(Arc::new(TuneLayout::build(&definition, &|_| None)));
    tune.set_image_raw("data", 0, 12.0)
        .expect("the owner takes a value");
    tune.set_image_raw("data0", 0, 99.0)
        .expect("the view takes a value");

    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "the view is never written, so the owner decides those bytes"
    );
}

#[test]
fn a_bit_field_and_its_word_agree_on_a_big_endian_link() {
    // The ownership mask is laid out in the codec's byte order, so on a
    // big-endian word the field is compared on the byte the codec writes
    // it to rather than on the one a little-endian mask would pick.
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = big
nPages = 1
pageSize = 16
page = 1
wide = scalar, U16, 0, \"x\", 1, 0
low = bits, U16, 0, [0:3]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let mut tune = Tune::new(Arc::new(TuneLayout::build(&definition, &|_| None)));

    // 0x0001 holds 1 in bits 0..3, so the field agrees with the word.
    tune.set_image_raw("wide", 0, 1.0).expect("takes a value");
    tune.set_image_raw("low", 0, 1.0).expect("takes a value");
    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "the field reads the bits the word already carries"
    );

    tune.set_image_raw("low", 0, 2.0).expect("takes a value");
    assert_eq!(
        layout.value_conflicts(IniPage::FIRST, &tune).len(),
        1,
        "the word says 1 where the field says 2"
    );
}

#[test]
fn a_bit_field_over_the_sign_bit_of_a_signed_word_agrees_with_it() {
    // A signed word is stored as its two's-complement pattern, and the
    // ownership mask has to keep that pattern instead of being clamped to
    // the signed range the way a value would be.
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 16
page = 1
wide = scalar, S16, 0, \"x\", 1, 0
top = bits, S16, 0, [15:15]
",
        &SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let mut tune = Tune::new(Arc::new(TuneLayout::build(&definition, &|_| None)));

    // 0x8000 is the field's bit set, and as a signed word it is -32768.
    tune.set_image_raw("wide", 0, -32_768.0)
        .expect("takes a value");
    tune.set_image_raw("top", 0, 1.0).expect("takes a value");
    assert!(
        layout.value_conflicts(IniPage::FIRST, &tune).is_empty(),
        "the field reads the sign bit the word already carries"
    );

    tune.set_image_raw("top", 0, 0.0).expect("takes a value");
    assert_eq!(
        layout.value_conflicts(IniPage::FIRST, &tune).len(),
        1,
        "the word has its sign bit set where the field says it is clear"
    );
}

#[test]
fn a_full_width_bit_alias_is_a_view_and_a_partial_one_is_not() {
    let definition = oxtuner_ini::Definition::parse(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
endianness = little
nPages = 1
pageSize = 8
page = 1
data = array, U08, 0, [4], \"\", 1, 0, 0, 255, 0
data0 = bits, U08, 0, [0:7]
data1 = bits, U08, 1, [0:7]
fan = bits, U08, 4, [1:1]
status = scalar, U08, 4, \"bits\", 1, 0
",
        &oxtuner_ini::SettingsContext::new(),
    )
    .expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(layout.is_alias("data0"), "a whole byte inside the array");
    assert!(layout.is_alias("data1"));
    assert!(!layout.is_alias("data"), "the array owns its bytes");
    assert!(
        !layout.is_alias("fan"),
        "a partial bit field is a control, not a view"
    );
    assert!(!layout.is_alias("status"), "a peer of the bit field");
}

#[test]
fn an_oversized_shape_drops_the_variable_with_an_issue() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
nPages = 1
pageSize = 1024
page = 1
big = array, U08, 0, [4000000000x4000000000], \"x\", 1, 0
",
        &SettingsContext::new(),
    )
    .expect("parses");

    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(layout.index("big").is_none(), "the variable is dropped");
    assert!(
        layout.issues().iter().any(|issue| {
            issue.kind == LayoutIssueKind::ShapeTooLarge && issue.name.as_deref() == Some("big")
        }),
        "{:?}",
        layout.issues()
    );
}

#[test]
fn a_shape_at_the_cell_cap_is_kept_and_one_past_it_is_dropped() {
    let definition = |shape: &str| {
        parse_str(
            &format!(
                "\
[MegaTune]
signature = \"speeduino 202501\"

[Constants]
nPages = 1
pageSize = 1024
page = 1
table = array, U08, 0, {shape}, \"x\", 1, 0
"
            ),
            &SettingsContext::new(),
        )
        .expect("parses")
    };

    let at_cap = TuneLayout::build(&definition("[256x256]"), &|_| None);
    assert!(at_cap.index("table").is_some());
    assert!(
        !at_cap
            .issues()
            .iter()
            .any(|issue| issue.kind == LayoutIssueKind::ShapeTooLarge)
    );

    let over = TuneLayout::build(&definition("[256x257]"), &|_| None);
    assert!(over.index("table").is_none());
    assert!(
        over.issues()
            .iter()
            .any(|issue| issue.kind == LayoutIssueKind::ShapeTooLarge)
    );
}

#[test]
fn a_pc_variable_keeps_its_declared_attributes() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[PcVariables]
bins = array, S16, [3], \"AFR\", 0.1, 0.0, -4.0, 4.0, 1
view = oddArray, U08, [4], \"\", 1, 0, 0, 255, 0, noMsqSave
",
        &SettingsContext::new(),
    )
    .expect("parses");

    let layout = TuneLayout::build(&definition, &|_| None);

    let bins = layout
        .variables()
        .iter()
        .find(|spec| spec.name == "bins")
        .expect("the array is in the layout");
    assert_eq!(bins.scale, Some(0.1));
    assert_eq!(bins.translate, Some(0.0));
    assert_eq!(bins.minimum, Some(-4.0));
    assert_eq!(bins.maximum, Some(4.0));
    assert_eq!(bins.digits, 1);

    let view = layout
        .variables()
        .iter()
        .find(|spec| spec.name == "view")
        .expect("the odd array is in the layout");
    assert!(view.controller_owned, "an oddArray view is read-only");
    assert!(view.no_msq_save, "the entry declares noMsqSave");
}

#[test]
fn an_oversized_pc_variable_shape_is_dropped() {
    let definition = parse_str(
        "\
[MegaTune]
signature = \"speeduino 202501\"

[PcVariables]
big = array, U08, [4000000000x4000000000], \"x\", 1, 0
",
        &SettingsContext::new(),
    )
    .expect("parses");

    let layout = TuneLayout::build(&definition, &|_| None);

    assert!(layout.index("big").is_none());
    assert!(
        layout.issues().iter().any(|issue| {
            issue.kind == LayoutIssueKind::ShapeTooLarge && issue.name.as_deref() == Some("big")
        }),
        "{:?}",
        layout.issues()
    );
}

#[test]
fn a_bit_field_must_fit_its_integer_word() {
    assert!(bit_field_can_round_trip(DataType::U08, 0, 7));
    assert!(bit_field_can_round_trip(DataType::U16, 0, 15));
    assert!(bit_field_can_round_trip(DataType::U32, 0, 31));
    assert!(bit_field_can_round_trip(DataType::M08, 0, 7));
    assert!(bit_field_can_round_trip(DataType::S08, 0, 7));
    assert!(bit_field_can_round_trip(DataType::S16, 0, 15));
    assert!(bit_field_can_round_trip(DataType::S32, 0, 31));

    assert!(!bit_field_can_round_trip(DataType::U16, 8, 23));
    assert!(!bit_field_can_round_trip(DataType::U64, 0, 7));
    assert!(!bit_field_can_round_trip(DataType::S64, 0, 7));
    assert!(!bit_field_can_round_trip(DataType::F32, 0, 7));
    assert!(!bit_field_can_round_trip(DataType::U16, 100, 5));
}

const DEFINITION: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 16
page = 1
reqFuel = scalar, U08, 0, "", 1, 0, 0, 3, 0
REQFUEL = scalar, U08, 1, "", 1, 0, 0, 3, 0
"#;

#[test]
fn a_declared_default_is_kept_as_declared() {
    const BOUNDED: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 16
page = 1
p = scalar, F32, 0, "", 0.145038, 0, 7.25, 101526, 0

[ConstantsExtensions]
defaultValue = p, 7.25
"#;

    let definition = parse_str(BOUNDED, &SettingsContext::new()).expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let spec = layout.variable("p").expect("p");

    // The definition declares this default; the declared range bounds an
    // edit, not the value the definition itself names.
    assert_eq!(
        spec.default_raw,
        spec.to_raw(7.25).expect("7.25 converts").raw,
        "a declared default is kept, not pulled to the written step"
    );
    let written = spec.format_file(spec.default_raw).expect("written");
    assert_eq!(written, "7.25", "the text carries the declared value");
}

#[test]
fn an_undefaulted_value_starts_at_raw_zero() {
    const OFFSET: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 16
page = 1
off = scalar, U08, 0, "", 1, -50, 0, 100, 0
"#;

    let definition = parse_str(OFFSET, &SettingsContext::new()).expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);
    let spec = layout.variable("off").expect("off");

    assert_eq!(
        spec.default_raw, 0.0,
        "a byte no file wrote is zero whatever the declared range says"
    );
    assert_eq!(
        spec.to_user(0.0).expect("converts"),
        -50.0,
        "the offset still applies to what the value reads as"
    );
}

#[test]
fn two_views_of_one_region_share_one_default() {
    const VIEWS: &str = r#"
[MegaTune]
signature = "speeduino 202501"

[Constants]
nPages = 1
pageSize = 512
page = 1
lambdaTable = array, U08, 0, [16x16], "Lambda", { 0.1 / stoich }, 0.0000, 0.00, 2.00, 3
afrTable = array, U08, lastOffset, [16x16], "AFR", 0.1, 0.0, 7, 25.5, 1
stoich = scalar, U08, 256, "", 0.1, 0, 0, 255, 1

[ConstantsExtensions]
defaultValue = stoich, 14.7
"#;

    let definition = parse_str(VIEWS, &SettingsContext::new()).expect("parses");
    let layout = TuneLayout::build(&definition, &|name| (name == "stoich").then_some(14.7));

    let lambda = layout.variable("lambdaTable").expect("lambda");
    let afr = layout.variable("afrTable").expect("afr");
    assert_eq!(lambda.address, afr.address, "the views share their bytes");
    assert_eq!(
        lambda.default_raw, afr.default_raw,
        "one byte region carries one default"
    );
    assert_eq!(
        lambda.default_raw, 0.0,
        "an undeclared default is the zero byte the controller holds"
    );

    let tune = Tune::new(Arc::new(layout));
    assert!(
        tune.layout()
            .value_conflicts(IniPage::FIRST, &tune)
            .is_empty(),
        "a tune that omits both views must not hold two values for one byte"
    );
}

#[test]
fn the_layout_index_is_case_insensitive_and_keeps_the_first_name() {
    let definition = parse_str(DEFINITION, &SettingsContext::new()).expect("parses");
    let layout = TuneLayout::build(&definition, &|_| None);

    let index = layout.index("reqFuel").expect("first spelling");
    assert_eq!(layout.index("REQFUEL"), Some(index));
    assert_eq!(layout.index("ReqFuel"), Some(index));
    assert!(layout.index("missing").is_none());

    assert_eq!(
        layout.variables().len(),
        1,
        "the case-insensitive duplicate is ignored"
    );
    assert!(
        layout
            .issues()
            .iter()
            .any(|issue| issue.message.contains("same name")),
        "the ignored duplicate is reported: {:?}",
        layout.issues()
    );
}
