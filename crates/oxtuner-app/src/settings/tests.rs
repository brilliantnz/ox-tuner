use super::pages::theme_options;
use super::*;

/// The dropdown stores the first element of each pair and displays the
/// second. Passing `(label, key)` made every selection read back as an
/// unknown key, so choosing Dark applied the default again and nothing
/// visible changed.
#[test]
fn theme_options_carry_the_key_as_value_and_the_label_as_text() {
    let options = theme_options();
    assert_eq!(options.len(), 3);

    for (value, label) in options {
        let preference = ThemePreference::from_key(value.as_ref());
        assert_eq!(
            preference.key(),
            value.as_ref(),
            "the stored value must be a key that round-trips"
        );
        assert_eq!(preference.label(), label.as_ref());
    }
}

/// Two entries must not share a value, or one of them can never be selected.
#[test]
fn theme_option_values_are_unique() {
    let mut values: Vec<_> = theme_options()
        .into_iter()
        .map(|(value, _)| value.to_string())
        .collect();
    values.sort();
    values.dedup();

    assert_eq!(values.len(), 3);
}
