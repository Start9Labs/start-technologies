use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::{Arc, Weak};
use std::time::Duration;

use clap::builder::ValueParserFactory;
use exver::{ExtendedVersion, VersionRange};
use imbl::Vector;
use imbl_value::{InternedString, Value};
use rpc_toolkit::Empty;
use rpc_toolkit::yajrc::RpcMethod;
use tokio::sync::watch;

use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::service::ProcedureName;
use crate::service::persistent_container::{PersistentContainer, ServiceState};
use crate::util::{FromStrParser, Never};

macro_rules! serialize_rpc_method {
    ($method:ty) => {
        impl serde::Serialize for $method {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }
    };
}

#[derive(Clone, serde::Deserialize, serde::Serialize, VisitVariants)]
#[serde(rename_all = "kebab-case")]
pub enum InitKind {
    Install,
    Update,
    Restore,
}

rpc_toolkit::reflect_ts!(InitKind);

#[derive(Clone, serde::Deserialize, serde::Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct InitParams {
    pub id: Guid,
    pub kind: Option<InitKind>,
}

rpc_toolkit::reflect_ts!(InitParams);

#[derive(Clone)]
pub struct Init;
impl RpcMethod for Init {
    type Params = InitParams;
    type Response = ();
    fn as_str<'a>(&'a self) -> &'a str {
        "init"
    }
}
serialize_rpc_method!(Init);

#[derive(Clone, serde::Deserialize, serde::Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BackupInitParams {
    pub id: Guid,
}

rpc_toolkit::reflect_ts!(BackupInitParams);
rpc_toolkit::ts_export!(BackupInitParams, namespaces = [""]);

#[derive(Clone)]
pub struct InitBackup;
impl RpcMethod for InitBackup {
    type Params = BackupInitParams;
    type Response = ();
    fn as_str<'a>(&'a self) -> &'a str {
        "init-backup"
    }
}
serialize_rpc_method!(InitBackup);

#[derive(Clone)]
pub struct Start;
impl RpcMethod for Start {
    type Params = Empty;
    type Response = ();
    fn as_str<'a>(&'a self) -> &'a str {
        "start"
    }
}
serialize_rpc_method!(Start);

#[derive(Clone)]
pub struct Stop;
impl RpcMethod for Stop {
    type Params = Empty;
    type Response = ();
    fn as_str<'a>(&'a self) -> &'a str {
        "stop"
    }
}
serialize_rpc_method!(Stop);

#[derive(Clone, serde::Deserialize, serde::Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ExitParams {
    id: Guid,
    /// VersionRange or ExtendedVersion
    target: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(ExitParams);
impl ExitParams {
    pub fn target_version(version: &ExtendedVersion) -> Self {
        Self {
            id: Guid::new(),
            target: Some(InternedString::from_display(version)),
        }
    }
    pub fn target_range(range: &VersionRange) -> Self {
        Self {
            id: Guid::new(),
            target: Some(InternedString::from_display(range)),
        }
    }
    pub fn target_str(s: &str) -> Self {
        Self {
            id: Guid::new(),
            target: Some(InternedString::intern(s)),
        }
    }
    pub fn uninstall() -> Self {
        Self {
            id: Guid::new(),
            target: None,
        }
    }
    pub fn is_uninstall(&self) -> bool {
        self.target.is_none()
    }
}

#[derive(Clone)]
pub struct Exit;
impl RpcMethod for Exit {
    type Params = ExitParams;
    type Response = ();
    fn as_str<'a>(&'a self) -> &'a str {
        "exit"
    }
}
serialize_rpc_method!(Exit);

#[derive(Clone, serde::Deserialize, serde::Serialize, VisitFields)]
pub struct ExecuteParams {
    id: Guid,
    procedure: String,
    input: Value,
    timeout: Option<u128>,
}

rpc_toolkit::reflect_ts!(ExecuteParams);
impl ExecuteParams {
    pub fn new(
        id: Guid,
        procedure: ProcedureName,
        input: Value,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            id,
            procedure: procedure.js_function_name(),
            input,
            timeout: timeout.map(|d| d.as_millis()),
        }
    }
}

#[derive(Clone)]
pub struct Execute;
impl RpcMethod for Execute {
    type Params = ExecuteParams;
    type Response = Value;
    fn as_str<'a>(&'a self) -> &'a str {
        "execute"
    }
}
serialize_rpc_method!(Execute);

#[derive(Clone)]
pub struct Sandbox;
impl RpcMethod for Sandbox {
    type Params = ExecuteParams;
    type Response = Value;
    fn as_str<'a>(&'a self) -> &'a str {
        "sandbox"
    }
}
serialize_rpc_method!(Sandbox);

#[derive(
    Clone,
    Copy,
    Debug,
    serde::Deserialize,
    serde::Serialize,
    VisitFields,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
)]
#[visit(ts(type = "z.number()"))]
pub struct CallbackId(u64);

rpc_toolkit::reflect_ts!(CallbackId);
impl CallbackId {
    pub fn register(self, container: &PersistentContainer) -> CallbackHandle {
        self.register_in(&container.state)
    }
    pub(super) fn register_in(self, state: &watch::Sender<ServiceState>) -> CallbackHandle {
        let this = Arc::new(self);
        let res = Arc::downgrade(&this);
        state.send_if_modified(|s| s.callbacks.insert(this));
        CallbackHandle(res)
    }
}
impl FromStr for CallbackId {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        u64::from_str(s).map_err(Error::from).map(Self)
    }
}
impl ValueParserFactory for CallbackId {
    type Parser = FromStrParser<Self>;
    fn value_parser() -> Self::Parser {
        FromStrParser::new()
    }
}

pub struct CallbackHandle(Weak<CallbackId>);
impl CallbackHandle {
    pub fn is_active(&self) -> bool {
        self.0.strong_count() > 0
    }
    pub fn params(
        self,
        registered: &mut BTreeSet<Arc<CallbackId>>,
        args: Vector<Value>,
    ) -> Option<CallbackParams> {
        if let Some(id) = self.0.upgrade() {
            if let Some(strong) = registered.get(&id) {
                if Arc::ptr_eq(strong, &id) {
                    registered.remove(&id);
                    return Some(CallbackParams::new(&*id, args));
                }
            }
        }
        None
    }
    pub fn take(&mut self) -> Self {
        Self(std::mem::take(&mut self.0))
    }
}

#[derive(Clone, serde::Deserialize, serde::Serialize, VisitFields)]
pub struct CallbackParams {
    id: u64,
    #[visit(ts(type = "z.array(z.any())"))]
    args: Vector<Value>,
}

rpc_toolkit::reflect_ts!(CallbackParams);
impl CallbackParams {
    fn new(id: &CallbackId, args: Vector<Value>) -> Self {
        Self { id: id.0, args }
    }
}

#[derive(Clone)]
pub struct Callback;
impl RpcMethod for Callback {
    type Params = CallbackParams;
    type Response = Never;
    fn as_str<'a>(&'a self) -> &'a str {
        "callback"
    }
}
serialize_rpc_method!(Callback);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_serialization_preserves_the_container_protocol_names() {
        fn name(method: impl RpcMethod + serde::Serialize, expected: &str) {
            assert_eq!(
                serde_json::to_value(method).unwrap(),
                serde_json::json!(expected)
            );
        }
        name(Init, "init");
        name(InitBackup, "init-backup");
        name(Start, "start");
        name(Stop, "stop");
        name(Exit, "exit");
        name(Execute, "execute");
        name(Sandbox, "sandbox");
        name(Callback, "callback");
    }
}
