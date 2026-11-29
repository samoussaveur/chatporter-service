use crate::workflow::Actor;
pub fn admin_can_delete(actor: &Actor) -> bool {
    matches!(actor.role.as_str(), "admin" | "regulateur")
}
