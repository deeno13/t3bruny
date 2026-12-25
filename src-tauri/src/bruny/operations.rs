//! The REST calls that change a machine, and the operations Bruny answers them with. Only
//! `resume` wakes a machine, and only the user or an agent asking for it leads there.

use super::rest::{BrunyApiError, BrunyRestClient, Vm};
use reqwest::Method;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use urlencoding::encode;

/// How a create, pause, resume or delete is going.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Operation {
    pub id: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub error: Option<OperationError>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct OperationError {
    pub code: Option<String>,
    pub message: Option<String>,
}

impl Operation {
    pub fn is_finished(&self) -> bool {
        matches!(self.status.as_str(), "succeeded" | "failed")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmAction {
    Pause,
    /// Not `/wake`, which refuses a machine that has auto-wake off.
    Resume,
}

impl BrunyRestClient {
    /// `None` when there is nothing to wait for.
    pub async fn vm_action(
        &self,
        vm_id: &str,
        action: VmAction,
    ) -> Result<Option<Operation>, BrunyApiError> {
        let action = match action {
            VmAction::Pause => "pause",
            VmAction::Resume => "resume",
        };
        let request = self
            .request(Method::POST, &format!("vms/{}/actions", encode(vm_id)))
            .json(&json!({ "action": action }));
        let mut answer: Value = self.send(request).await?;
        // Bruny answers `{"vm", "operation"}`; a bare operation is understood too.
        let operation = if answer.get("kind").is_some() {
            answer
        } else {
            answer
                .get_mut("operation")
                .map(Value::take)
                .unwrap_or_default()
        };
        Ok(serde_json::from_value(operation)?)
    }

    /// Bruny holds the answer until the operation finishes, 20 seconds at most.
    pub async fn operation(&self, id: &str) -> Result<Operation, BrunyApiError> {
        let request = self.request(Method::GET, &format!("operations/{}?wait=20", encode(id)));
        self.send(request).await
    }

    pub async fn vm(&self, vm_id: &str) -> Result<Vm, BrunyApiError> {
        self.send(self.request(Method::GET, &format!("vms/{}", encode(vm_id))))
            .await
    }

    pub async fn set_locked(&self, vm_id: &str, locked: bool) -> Result<(), BrunyApiError> {
        let request = self
            .request(Method::PATCH, &format!("vms/{}", encode(vm_id)))
            .json(&json!({ "locked": locked }));
        self.send::<IgnoredAny>(request).await.map(drop)
    }

    /// A machine that is already gone counts as deleted.
    pub async fn delete_vm(&self, vm_id: &str) -> Result<(), BrunyApiError> {
        let request = self.request(Method::DELETE, &format!("vms/{}", encode(vm_id)));
        match self.send::<IgnoredAny>(request).await {
            Err(e) if e.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(()),
            answer => answer.map(drop),
        }
    }
}
