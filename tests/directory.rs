use chatporter_service::directory::{DirectoryUser, restrict};
fn user(id: &str) -> DirectoryUser {
    DirectoryUser {
        user_id: id.into(),
        display_name: Some("Élodie Martin".into()),
    }
}
#[test]
fn institution_is_exact_self_and_remote_are_excluded() {
    let result = restrict(
        vec![
            user("@me:clinic.test"),
            user("@a:clinic.test"),
            user("@b:elsewhere.test"),
            user("@c:fakeclinic.test"),
            user("@a:clinic.test"),
            user("malformed"),
        ],
        "clinic.test",
        "@me:clinic.test",
        20,
        false,
    );
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].user_id, "@a:clinic.test");
    assert!(!result.limited);
}
#[test]
fn truncation_is_reported_and_offline_accounts_are_not_filtered() {
    let result = restrict(
        vec![user("@a:clinic.test"), user("@b:clinic.test")],
        "clinic.test",
        "@me:clinic.test",
        1,
        false,
    );
    assert_eq!(result.results.len(), 1);
    assert!(result.limited);
    assert!(restrict(vec![], "clinic.test", "@me:clinic.test", 20, true).limited);
}
