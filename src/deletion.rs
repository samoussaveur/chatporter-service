use crate::workflow::Actor;
pub fn admin_can_delete(actor: &Actor) -> bool {
    actor.role == "admin"
}
