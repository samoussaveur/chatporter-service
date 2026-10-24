use chatporter_service::interop::{FhirR4, Hl7V26, InteropError, Mapping};
use serde_json::{Value, json};
fn mapping() -> Mapping {
    Mapping::new(
        [("HM", "urn:example:ipp"), ("HM_VISIT", "urn:example:visit")],
        "urn:example:location",
    )
}
fn bundle() -> Value {
    serde_json::from_str(include_str!("fixtures/sih/admit.json")).unwrap()
}
fn hl7() -> String {
    include_str!("fixtures/sih/admit.hl7").to_owned()
}
#[test]
fn equivalent_patient_encounter_and_locations_without_identity_qualification() {
    let h = Hl7V26::new(mapping()).decode(&hl7()).unwrap();
    let f = FhirR4::new(mapping()).decode(&bundle()).unwrap();
    assert_eq!(h.context, f);
    assert_eq!(h.message_id, "MSG-001");
    assert_eq!(h.event, "A01");
    assert_eq!(f.patient.birth_date.as_deref(), Some("1980-02-03"));
    assert!(!serde_json::to_string(&f).unwrap().contains("qualified"));
}
#[test]
fn hl7_rejects_unsupported_version_event_and_unknown_authority() {
    for input in [
        hl7().replace("2.6", "2.5.1"),
        hl7().replace("A01", "A40"),
        hl7().replace("^^^HM^", "^^^UNKNOWN^"),
    ] {
        assert!(Hl7V26::new(mapping()).decode(&input).is_err());
    }
}
#[test]
fn hl7_handles_repetitions_escapes_nulls_and_partial_dates() {
    let input = hl7()
        .replace("P001^^^HM^MR", "P001^^^HM^MR~INS-TEST^^^HM^NI")
        .replace("FICTIF^", r"FIC\F\TIF^")
        .replace("19800203", "1980");
    let h = Hl7V26::new(mapping()).decode(&input).unwrap();
    assert_eq!(h.context.patient.identifiers.len(), 2);
    assert_eq!(h.context.patient.names[0].family, "FIC|TIF");
    assert_eq!(h.context.patient.birth_date.as_deref(), Some("1980"));
    let input = hl7().replace("19800203", "\"\"").replace("|F\r", "|U\r");
    let h = Hl7V26::new(mapping()).decode(&input).unwrap();
    assert!(h.context.patient.birth_date.is_none());
    assert_eq!(h.context.patient.gender.as_deref(), Some("unknown"));
}
#[test]
fn malformed_inputs_do_not_panic_or_invent_missing_identity() {
    for input in [
        "",
        "PID|x",
        "MSH|^~\\&",
        &hl7().replace("19800203", "19800231"),
        &hl7().replace("P001^^^HM^MR", ""),
    ] {
        assert!(Hl7V26::new(mapping()).decode(input).is_err());
    }
    let mut b = bundle();
    b["entry"][0]["resource"]["birthDate"] = json!("1980-02-31");
    assert!(FhirR4::new(mapping()).decode(&b).is_err());
}
#[test]
fn fhir_rejects_wrong_type_ambiguous_encounter_and_unresolved_references() {
    let mut b = bundle();
    b["resourceType"] = json!("Patient");
    assert_eq!(
        FhirR4::new(mapping()).decode(&b).unwrap_err(),
        InteropError::Unsupported
    );
    let mut b = bundle();
    let extra = b["entry"][1].clone();
    b["entry"].as_array_mut().unwrap().push(extra);
    assert!(FhirR4::new(mapping()).decode(&b).is_err());
    let mut b = bundle();
    b["entry"][1]["resource"]["subject"]["reference"] = json!("https://outside.invalid/Patient/p1");
    assert!(FhirR4::new(mapping()).decode(&b).is_err());
}
#[test]
fn fhir_location_cycles_and_multiple_active_locations_are_rejected() {
    let mut b = bundle();
    b["entry"][2]["resource"]["partOf"] = json!({"reference":"Location/bed"});
    assert!(FhirR4::new(mapping()).decode(&b).is_err());
    let mut b = bundle();
    let loc = b["entry"][1]["resource"]["location"][0].clone();
    b["entry"][1]["resource"]["location"]
        .as_array_mut()
        .unwrap()
        .push(loc);
    assert!(FhirR4::new(mapping()).decode(&b).is_err());
}
#[test]
fn discharge_is_not_a_transport_transition_and_update_does_not_invent_stay_status() {
    let h = Hl7V26::new(mapping())
        .decode(&hl7().replace("A01", "A03"))
        .unwrap();
    assert_eq!(h.context.encounter.status.as_deref(), Some("finished"));
    let h = Hl7V26::new(mapping())
        .decode(
            &hl7()
                .replace("ADT^A01^ADT_A01", "ADT^A08^ADT_A01")
                .replace("EVN|A01|", "EVN|A08|"),
        )
        .unwrap();
    assert!(h.context.encounter.status.is_none());
}
#[test]
fn hl7_uses_declared_field_separator_and_utf8_only_when_declared() {
    let input = hl7().replace("FICTIF^", r"FIC\F\TIF^").replace('|', "*");
    let h = Hl7V26::new(mapping()).decode(&input).unwrap();
    assert_eq!(h.context.patient.names[0].family, "FIC*TIF");
    let mut lines: Vec<String> = hl7().split('\r').map(str::to_owned).collect();
    let mut fields: Vec<String> = lines[0].split('|').map(str::to_owned).collect();
    fields.resize(18, String::new());
    fields[17] = "UNICODE UTF-8".into();
    lines[0] = fields.join("|");
    let input = lines.join("\r").replace("Camille", "Camillé");
    assert_eq!(
        Hl7V26::new(mapping())
            .decode(&input)
            .unwrap()
            .context
            .patient
            .names[0]
            .given[0],
        "Camillé"
    );
    assert!(
        Hl7V26::new(mapping())
            .decode(&input.replace("UNICODE UTF-8", "8859/1"))
            .is_err()
    );
}
#[test]
fn fhir_inactive_patient_wrong_authority_and_invalid_gender_are_not_guessed() {
    for (field, value) in [
        ("active", json!(false)),
        ("gender", json!("F")),
        (
            "identifier",
            json!([{"system":"urn:unknown","value":"P001"}]),
        ),
    ] {
        let mut b = bundle();
        b["entry"][0]["resource"][field] = value;
        assert!(FhirR4::new(mapping()).decode(&b).is_err());
    }
}
#[test]
fn hl7_rejects_wrong_structure_bad_escapes_duplicate_segments_and_unsupported_encoding() {
    for input in [
        hl7().replace("ADT^A01^ADT_A01", "ADT^A01^ADT_A03"),
        hl7().replace("FICTIF", r"FIC\Zunknown\TIF"),
        format!("{}PID|duplicate\r", hl7()),
    ] {
        assert!(Hl7V26::new(mapping()).decode(&input).is_err());
    }
}
#[test]
fn hl7_requires_event_record_and_non_null_name() {
    let input = hl7().replace("EVN|A01|20261024120000+0200\r", "");
    assert!(Hl7V26::new(mapping()).decode(&input).is_err());
    let input = hl7().replace("FICTIF^Camille^^^^^L", "\"\"^");
    assert!(Hl7V26::new(mapping()).decode(&input).is_err());
}
#[test]
fn malformed_multibyte_encoding_characters_are_an_error_not_a_panic() {
    assert!(
        Hl7V26::new(mapping())
            .decode(&hl7().replace("^~\\&", "éé"))
            .is_err()
    );
}
#[test]
fn all_four_supported_adt_events_are_explicit_and_transfer_keeps_new_location() {
    for (event, structure, status) in [
        ("A01", "ADT_A01", Some("in-progress")),
        ("A02", "ADT_A02", Some("in-progress")),
        ("A03", "ADT_A03", Some("finished")),
        ("A08", "ADT_A01", None),
    ] {
        let input = hl7()
            .replace("ADT^A01^ADT_A01", &format!("ADT^{event}^{structure}"))
            .replace("EVN|A01|", &format!("EVN|{event}|"))
            .replace("BED_1", "BED_2");
        let result = Hl7V26::new(mapping()).decode(&input).unwrap();
        assert_eq!(result.event, event);
        assert_eq!(result.facility, "RECETTE");
        assert_eq!(result.context.encounter.status.as_deref(), status);
        assert_eq!(
            result.context.location.unwrap().bed.as_deref(),
            Some("BED_2")
        );
    }
}
#[test]
fn unmodelled_name_components_are_not_silently_discarded() {
    assert!(
        Hl7V26::new(mapping())
            .decode(&hl7().replace("FICTIF^Camille^^^^^L", "FICTIF^Camille^^Jr^^^L"))
            .is_err()
    );
    let mut b = bundle();
    b["entry"][0]["resource"]["name"][0]["prefix"] = json!(["Dr"]);
    assert!(FhirR4::new(mapping()).decode(&b).is_err());
}
