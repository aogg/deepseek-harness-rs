//! Host-side bridge for the official rc.2 `remoteConnection/*` and
//! `deviceHub/*` Typert Remote methods. The Rust host owns the real remote
//! connection state in `dsh-host`; this trait keeps `apiproxy` independent of
//! that crate while exposing the methods on the remote mux.

use serde_json::Value;

pub trait RemoteConnectionOps: Send + Sync {
    fn status(&self, ticket_id: Option<&str>) -> Value;
    fn create_ticket(&self) -> Result<Value, String>;
    fn cancel_ticket(&self, id: &str) -> Value;
    fn login_url(&self) -> Result<String, String>;
    fn pairing_requests(&self) -> Value;
    fn decide_pairing(&self, id: &str, decision: &str) -> Value;
    fn devices(&self) -> Value;
    fn request_logout(&self, device_id: &str, current_device_id: Option<&str>) -> Result<Value, String>;
    fn report_browser_details(&self, details: &Value);
    fn report_recognition(&self, source: &str, evidence: &Value);
    fn host_id(&self) -> String;
}
