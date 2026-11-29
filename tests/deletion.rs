use chatporter_service::{deletion::admin_can_delete, workflow::Actor};
#[test]
fn only_admin_and_regulator_can_delete_decision_20261129() {
    for role in ["standard", "brancardier", "unknown"] {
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

#[test]
fn regulator_can_delete_by_owner_decision_20261129() {
    assert!(admin_can_delete(&Actor {
        id: "r".into(),
        name: "R".into(),
        role: "regulateur".into()
    }));
}
