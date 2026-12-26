pub mod autoping;
pub mod backup;
pub mod stall;
pub mod tunnel;

use crate::AppState;

pub fn start_all(state: &AppState) {
    autoping::start(state);
    backup::start(state);
    stall::start(state);
    tunnel::start(state);
}

pub(crate) fn stall_payload() -> serde_json::Value {
    stall::payload()
}

