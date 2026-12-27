use pg_query::{parse_plpgsql, parse_plpgsql_with_catalog, PlpgsqlCatalog, PlpgsqlType};

fn catalog() -> PlpgsqlCatalog {
    PlpgsqlCatalog {
        namespaces: [("pg_catalog".into(), 11), ("app".into(), 900001)].into_iter().collect(),
        search_path: vec!["pg_catalog".into(), "app".into()],
        types: vec![PlpgsqlType {
            oid: 900002,
            namespace_oid: 900001,
            name: "positive".into(),
            length: 4,
            by_value: true,
            type_kind: b'd',
            category: b'N',
            alignment: b'i',
            storage: b'p',
            array_oid: 900003,
            element_oid: 0,
            base_type_oid: 23,
            collation_oid: 0,
            subscript_handler_oid: 0,
        }],
    }
}

#[test]
fn unassigned_records_preserve_distinct_declared_type_oids() {
    let mut types = catalog();
    let base = types.types[0].clone();
    let mut expected = Vec::new();
    for (name, oid) in [("first_row", 2_147_483_670), ("other_row", 2_147_483_671)] {
        types.types.push(PlpgsqlType {
            name: name.into(),
            oid,
            type_kind: b'c',
            category: b'C',
            length: -1,
            by_value: false,
            alignment: b'd',
            storage: b'x',
            array_oid: 0,
            base_type_oid: 0,
            ..base.clone()
        });
        expected.push(u64::from(oid));
    }
    let parsed = parse_plpgsql_with_catalog("DO $$DECLARE a app.first_row; b app.other_row; BEGIN NULL; END$$", &types).unwrap();
    let records: Vec<_> = parsed[0]["PLpgSQL_function"]["datums"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d.get("PLpgSQL_rec"))
        .map(|r| r["rectypeid"].as_u64().unwrap())
        .collect();
    assert_eq!(records, expected);
}

#[test]
fn catalog_domain_declarations_keep_defaults_and_scalar_datums() {
    let parsed = parse_plpgsql_with_catalog("CREATE FUNCTION f(arg app.positive) RETURNS integer AS $$ DECLARE local_value CONSTANT positive NOT NULL := 7; BEGIN RETURN local_value; END $$ LANGUAGE plpgsql", &catalog()).unwrap();
    let datums = parsed[0]["PLpgSQL_function"]["datums"].as_array().unwrap();
    let local =
        datums.iter().filter_map(|datum| datum.get("PLpgSQL_var")).find(|datum| datum["refname"] == "local_value").expect("domain is a scalar datum");
    assert_eq!(local["datatype"]["PLpgSQL_type"]["typname"], "positive");
    assert_eq!(local["datatype"]["PLpgSQL_type"]["typoid"], 900002);
    assert_eq!(local["isconst"], true);
    assert_eq!(local["notnull"], true);
    assert!(local.get("default_val").is_some());
    assert!(datums.iter().any(|datum| datum["PLpgSQL_var"]["refname"] == "arg"));
}

#[test]
fn catalog_type_oids_distinguish_quoted_domains_and_their_arrays() {
    let mut catalog = catalog();
    catalog.types[0].name = "Mixed.Domain".into();
    catalog.types.push(PlpgsqlType {
        oid: 900003,
        namespace_oid: 900001,
        name: "_Mixed.Domain".into(),
        length: -1,
        by_value: false,
        type_kind: b'b',
        category: b'A',
        alignment: b'i',
        storage: b'x',
        array_oid: 0,
        element_oid: 900002,
        base_type_oid: 0,
        collation_oid: 0,
        subscript_handler_oid: 6179,
    });
    let parsed = parse_plpgsql_with_catalog(
        r#"CREATE FUNCTION f() RETURNS integer AS $$ DECLARE scalar_value "Mixed.Domain" := 7; array_value "Mixed.Domain"[] := ARRAY[7]; BEGIN RETURN scalar_value; END $$ LANGUAGE plpgsql"#,
        &catalog,
    ).unwrap();
    let datums = parsed[0]["PLpgSQL_function"]["datums"].as_array().unwrap();
    for (name, oid) in [("scalar_value", 900002), ("array_value", 900003)] {
        let variable = datums.iter().filter_map(|datum| datum.get("PLpgSQL_var")).find(|datum| datum["refname"] == name).unwrap();
        assert_eq!(variable["datatype"]["PLpgSQL_type"]["typoid"], oid);
        assert!(variable.get("default_val").is_some());
    }
}

#[test]
fn catalog_scope_does_not_escape_a_parse_or_thread() {
    let source = "CREATE FUNCTION f() RETURNS integer AS $$ DECLARE local_value positive; BEGIN RETURN local_value; END $$ LANGUAGE plpgsql";
    let standalone = parse_plpgsql(source);
    assert!(standalone.as_ref().unwrap().to_string().contains("PLpgSQL_rec"));
    for _ in 0..3 {
        let parsed = parse_plpgsql_with_catalog(source, &catalog()).unwrap();
        assert!(parsed.to_string().contains("PLpgSQL_var"));
        assert_eq!(parse_plpgsql(source), standalone);
    }
    let threads = (0..4).map(|_| std::thread::spawn(move || parse_plpgsql_with_catalog(source, &catalog()).unwrap())).collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap();
    }
}

#[test]
fn malformed_catalog_metadata_is_an_error_and_does_not_poison_later_parses() {
    let source = "CREATE FUNCTION f(value app.positive) RETURNS integer AS $$ BEGIN RETURN 1; END $$ LANGUAGE plpgsql";
    let mut invalid = catalog();
    invalid.types[0].length = 0;
    assert!(parse_plpgsql_with_catalog(source, &invalid).unwrap_err().to_string().contains("invalid type metadata"));
    assert!(parse_plpgsql_with_catalog(source, &catalog()).is_ok());
    invalid.types[0].name = "positive\0invalid".into();
    assert!(parse_plpgsql_with_catalog(source, &invalid).is_err());
}

#[test]
fn resolved_return_type_selects_trigger_context_in_both_compile_modes() {
    use pg_query::{parse_plpgsql_with_mode, ParseOptions, PlpgsqlCompileMode};

    let mut types = catalog();
    types.search_path = vec!["app".into(), "pg_catalog".into()];
    for (name, body, special_variable) in [("trigger", "RETURN NEW;", "new"), ("event_trigger", "RETURN;", "tg_event")] {
        types.types[0].name = name.into();
        for mode in [PlpgsqlCompileMode::Validate, PlpgsqlCompileMode::Runtime] {
            let parse = |source: &str| parse_plpgsql_with_mode(source, Some(&types), ParseOptions::default(), mode).result;
            for spelling in [name.to_owned(), format!("app.{name}")] {
                let source = format!("CREATE FUNCTION f(v app.{name}) RETURNS {spelling} LANGUAGE plpgsql AS $$ BEGIN RETURN v; END $$");
                parse(&source).unwrap_or_else(|err| panic!("{spelling} {mode:?}: {err}"));
            }
            let source = format!("CREATE FUNCTION f() RETURNS pg_catalog.{name} LANGUAGE plpgsql AS $$ BEGIN {body} END $$");
            let tree = parse(&source).unwrap();
            let datums = tree[0]["PLpgSQL_function"]["datums"].as_array().unwrap();
            assert!(datums.iter().any(|datum| { datum.as_object().unwrap().values().any(|d| d["refname"] == special_variable) }), "{name} {mode:?}");
        }
    }
}

#[test]
fn declared_collations_preserve_components_without_inventing_an_inherited_name() {
    use pg_query::{parse_plpgsql_with_mode, ParseOptions, PlpgsqlCompileMode};
    let source = r#"CREATE FUNCTION f(t text) RETURNS text LANGUAGE plpgsql AS $$
        DECLARE inherited text := t;
                custom text COLLATE "App.Schema"."Mixed.Case" := t;
                quoted text COLLATE pg_catalog."C" := t;
                ordinary text COLLATE SomeName := t;
        BEGIN RETURN custom; END $$"#;
    let types = catalog();
    for mode in [PlpgsqlCompileMode::Validate, PlpgsqlCompileMode::Runtime] {
        for declarations in [None, Some(&types)] {
            let result = parse_plpgsql_with_mode(source, declarations, ParseOptions::default(), mode).result.unwrap();
            let variables = result[0]["PLpgSQL_function"]["datums"].as_array().unwrap();
            let identifiers = |name: &str| {
                let variable = variables.iter().map(|entry| &entry["PLpgSQL_var"]).find(|var| var["refname"] == name).unwrap();
                &variable["datatype"]["PLpgSQL_type"]["collation_identifiers"]
            };
            assert!(identifiers("inherited").is_null());
            assert_eq!(identifiers("custom"), &serde_json::json!(["App.Schema", "Mixed.Case"]));
            assert_eq!(identifiers("quoted"), &serde_json::json!(["pg_catalog", "C"]));
            assert_eq!(identifiers("ordinary"), &serde_json::json!(["somename"]));
        }
    }
}
