use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Waiting,
    InProgress,
    Instruction,
    Archived,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assignment {
    pub status: Status,
    pub assignee: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub id: String,
    pub role: String,
    pub name: String,
}
impl Actor {
    pub fn manager(&self) -> bool {
        matches!(self.role.as_str(), "brancardier" | "regulateur" | "admin")
    }
    pub fn regulator(&self) -> bool {
        matches!(self.role.as_str(), "regulateur" | "admin")
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Assign,
    Resume,
    Unassign,
    Instruction { message: String },
    Close { reason: String, explanation: String },
    Reopen,
}

/// Pure transition rules. The caller must lock the persisted row and check its version.
pub fn apply(
    current: &Assignment,
    actor: &Actor,
    action: &Action,
) -> Result<Assignment, &'static str> {
    if !actor.manager() {
        return Err("Vous n’avez pas la permission de gérer les demandes.");
    }
    let mut next = current.clone();
    match action {
        Action::Assign => {
            if current.status != Status::Waiting || current.assignee.is_some() {
                return Err(
                    "Cette demande est déjà affectée ou n’est plus en attente d’affectation.",
                );
            }
            next.status = Status::InProgress;
            next.assignee = Some(actor.id.clone());
        }
        Action::Resume => {
            if current.status != Status::Instruction
                || current.assignee.as_deref() != Some(&actor.id)
            {
                return Err(
                    "Seule la personne affectée peut reprendre cette demande en attente d’instruction.",
                );
            }
            next.status = Status::InProgress;
        }
        Action::Unassign => {
            if current.status == Status::Archived || current.assignee.is_none() {
                return Err("Aucune personne n’est affectée à cette demande.");
            }
            if current.assignee.as_deref() != Some(&actor.id) && !actor.regulator() {
                return Err(
                    "Seul l’affecté, un Régulateur ou un Admin peut désaffecter cette demande.",
                );
            }
            next.status = Status::Waiting;
            next.assignee = None;
        }
        Action::Instruction { message } => {
            if current.status != Status::InProgress {
                return Err("Cette transition est disponible depuis En cours de traitement.");
            }
            if message.trim().is_empty() {
                return Err("Un message est obligatoire pour demander une instruction.");
            }
            next.status = Status::Instruction;
        }
        Action::Close {
            reason,
            explanation,
        } => {
            if current.status == Status::Archived {
                return Err("Cette demande est déjà archivée.");
            }
            if current.assignee.as_deref().is_some_and(|id| id != actor.id) {
                return Err("Seule la personne affectée peut clôturer cette demande.");
            }
            if !matches!(
                reason.as_str(),
                "accompli" | "annulation" | "doublon" | "impossibilite"
            ) {
                return Err("Choisissez un motif de clôture valide.");
            }
            if current.assignee.is_none() && explanation.trim().is_empty() {
                return Err(
                    "Une explication est obligatoire pour clôturer une demande sans affectation.",
                );
            }
            next.status = Status::Archived;
            next.assignee = None;
            next.reason = Some(reason.clone());
        }
        Action::Reopen => {
            if current.status != Status::Archived {
                return Err("Seule une demande archivée peut être désarchivée.");
            }
            next.status = Status::Waiting;
            next.assignee = None;
            next.reason = None;
        }
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn actor(id: &str, role: &str) -> Actor {
        Actor {
            id: id.into(),
            role: role.into(),
            name: id.into(),
        }
    }
    fn waiting() -> Assignment {
        Assignment {
            status: Status::Waiting,
            assignee: None,
            reason: None,
        }
    }
    #[test]
    fn instruction_requires_started_treatment_and_message_preserving_assignment() {
        let who = actor("a", "brancardier");
        let action = Action::Instruction {
            message: "Destination à confirmer".into(),
        };
        assert!(apply(&waiting(), &who, &action).is_err());
        let taken = apply(&waiting(), &who, &Action::Assign).unwrap();
        assert!(
            apply(
                &taken,
                &who,
                &Action::Instruction {
                    message: "  ".into()
                }
            )
            .is_err()
        );
        let orange = apply(&taken, &who, &action).unwrap();
        assert_eq!(orange.status, Status::Instruction);
        assert_eq!(orange.assignee, taken.assignee);
        assert!(apply(&orange, &who, &action).is_err());
        let archived = Assignment {
            status: Status::Archived,
            assignee: None,
            reason: Some("accompli".into()),
        };
        assert!(apply(&archived, &who, &action).is_err());
    }
    #[test]
    fn standard_cannot_treat() {
        assert!(apply(&waiting(), &actor("a", "standard"), &Action::Assign).is_err());
    }
    #[test]
    fn assignment_is_unique() {
        let taken = apply(&waiting(), &actor("a", "brancardier"), &Action::Assign).unwrap();
        assert!(apply(&taken, &actor("b", "admin"), &Action::Assign).is_err());
    }
    #[test]
    fn orange_resumption_belongs_to_assignee() {
        let orange = Assignment {
            status: Status::Instruction,
            assignee: Some("a".into()),
            reason: None,
        };
        assert!(apply(&orange, &actor("b", "admin"), &Action::Resume).is_err());
        let next = apply(&orange, &actor("a", "brancardier"), &Action::Resume).unwrap();
        assert_eq!(next.status, Status::InProgress);
        assert_eq!(next.assignee.as_deref(), Some("a"));
    }
    #[test]
    fn regulator_can_unassign_orange_and_assignee_can_withdraw() {
        let orange = Assignment {
            status: Status::Instruction,
            assignee: Some("a".into()),
            reason: None,
        };
        for who in [
            actor("a", "brancardier"),
            actor("b", "regulateur"),
            actor("c", "admin"),
        ] {
            let next = apply(&orange, &who, &Action::Unassign).unwrap();
            assert_eq!(next.status, Status::Waiting);
            assert!(next.assignee.is_none());
        }
        assert!(apply(&orange, &actor("b", "brancardier"), &Action::Unassign).is_err());
    }
    #[test]
    fn closing_is_reserved_and_archive_has_no_assignee() {
        let taken = apply(&waiting(), &actor("a", "brancardier"), &Action::Assign).unwrap();
        let close = Action::Close {
            reason: "accompli".into(),
            explanation: String::new(),
        };
        assert!(apply(&taken, &actor("b", "admin"), &close).is_err());
        let archived = apply(&taken, &actor("a", "brancardier"), &close).unwrap();
        assert_eq!(archived.status, Status::Archived);
        assert!(archived.assignee.is_none());
        assert!(apply(&archived, &actor("a", "admin"), &Action::Unassign).is_err());
        let reopened = apply(&archived, &actor("a", "admin"), &Action::Reopen).unwrap();
        assert_eq!(reopened.status, Status::Waiting);
        assert!(reopened.assignee.is_none());
    }
    #[test]
    fn unassigned_closure_needs_explanation() {
        let who = actor("a", "brancardier");
        assert!(
            apply(
                &waiting(),
                &who,
                &Action::Close {
                    reason: "doublon".into(),
                    explanation: " ".into()
                }
            )
            .is_err()
        );
        assert!(
            apply(
                &waiting(),
                &who,
                &Action::Close {
                    reason: "doublon".into(),
                    explanation: "Double saisie".into()
                }
            )
            .is_ok()
        );
    }
}
