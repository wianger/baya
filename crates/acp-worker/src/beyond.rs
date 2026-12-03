//! Notifications from the agent that are not about the session, the same in
//! both ACP versions.

use agent_client_protocol::UntypedMessage;
use core_schema::event::Severity;

use crate::patch::Canonical;

/// What a notification other than `session/update` means for the session.
/// `None` when the adapter has no mapping for it: the caller records a gap.
pub(crate) fn notification(n: &UntypedMessage) -> Option<Vec<Canonical>> {
    // Extensions (ACP "Extensibility"): a client MUST ignore those it does
    // not recognize, and Cockpit recognizes none.
    if n.method.starts_with('_') {
        return Some(Vec::new());
    }
    match n.method.as_str() {
        // Account state, not session content. The accounts are never
        // recorded: the log is the session's, and they are the user's.
        "auth/status_update" => match n.params.get("state")?.as_str()? {
            "unauthenticated" => Some(vec![Canonical::Notice {
                severity: Severity::Warning,
                title: "The agent needs you to sign in".to_owned(),
                description: None,
            }]),
            // Signed in, not needed, unknown, or a state of a future ACP:
            // nothing the session can act on.
            _ => Some(Vec::new()),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(method: &str, params: &serde_json::Value) -> UntypedMessage {
        UntypedMessage::new(method, params).expect("a JSON object")
    }

    #[test]
    fn account_state_is_never_recorded() {
        let signed_in = json!({
            "state": "authenticated",
            "accounts": [{ "label": "Pro", "email": "someone@example.com", "active": true }],
        });
        assert_eq!(
            notification(&message("auth/status_update", &signed_in)),
            Some(Vec::new())
        );
        assert_eq!(
            notification(&message("_vendor/anything", &signed_in)),
            Some(Vec::new())
        );
        let signed_out = json!({ "state": "unauthenticated" });
        assert!(matches!(
            notification(&message("auth/status_update", &signed_out)).as_deref(),
            Some([Canonical::Notice {
                severity: Severity::Warning,
                ..
            }])
        ));
        assert_eq!(
            notification(&message("auth/status_update", &json!({}))),
            None
        );
        assert_eq!(notification(&message("fs/watch", &json!({}))), None);
    }
}
