use chatporter_service::{deletion::admin_can_delete, workflow::Actor};
#[test]
fn only_admin_can_delete_even_if_other_roles_manage_requests() {
    for role in ["standard", "brancardier", "regulateur"] {
        assert!(!admin_can_delete(&Actor {
            id: "a".into(),
            name: "A".into(),
            role: role.into()
        }));
    }
    assert!(admin_can_delete(&Actor {
        id: "a".into(),
        name: "A".into(),
        role: "admin".into()
    }));
}
