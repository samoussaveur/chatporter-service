use chatporter_service::contacts::merge;
use serde_json::json;
#[test]
fn adding_twice_preserves_existing_and_deduplicates() {
    let old = vec![json!({"mxid":"@a:clinic.test","display_name":"A"})];
    let batch = vec![json!({"mxid":"@b:clinic.test","display_name":"B"})];
    let once = merge(old, batch.clone()).unwrap();
    let twice = merge(once, batch).unwrap();
    assert_eq!(twice.len(), 2);
    assert_eq!(twice[1]["active"], true);
    assert_eq!(twice[1]["id"], "@b:clinic.test");
}
#[test]
fn malformed_batch_cannot_overwrite_saved_contacts() {
    assert!(merge(vec![], vec![json!({"mxid":"wrong"})]).is_err());
    assert!(merge(vec![], vec![json!("not an object")]).is_err());
}
#[test]
fn adding_an_existing_contact_does_not_erase_optional_information() {
    let old =
        vec![json!({"mxid":"@a:clinic.test","display_name":"A","emails":["fictif@example.test"]})];
    let result = merge(
        old,
        vec![json!({"mxid":"@a:clinic.test","display_name":"A","emails":null})],
    )
    .unwrap();
    assert_eq!(result[0]["emails"], json!(["fictif@example.test"]));
}
