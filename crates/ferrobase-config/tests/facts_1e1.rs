//! Facts B2 and B3 of docs/plans/2026-12-12-services-1e-config-facts.md.

#[test]
fn b2_toml_values_as_json() {
    let table: toml::Table = toml::from_str(
        "[serverCode]\nwriteRuntimes = 4\n[http]\nsourceMaps = true\npublicUrl = \"https://a.example\"\nallowOrigin = [\"https://b.example\"]\n",
    )
    .unwrap();
    let json = serde_json::to_value(&table).unwrap();
    assert_eq!(json["serverCode"]["writeRuntimes"].to_string(), "4");
    assert_eq!(json["http"]["sourceMaps"], serde_json::Value::Bool(true));
    assert_eq!(json["http"]["allowOrigin"][0], "https://b.example");
}

#[test]
fn b3_a_repeated_key_is_an_error() {
    assert!(toml::from_str::<toml::Table>("a = 1\na = 2\n").is_err());
}

#[test]
fn b3_a_date_is_a_datetime_value() {
    let table: toml::Table = toml::from_str("d = 1979-05-27\n").unwrap();
    assert!(matches!(table["d"], toml::Value::Datetime(_)));
}
