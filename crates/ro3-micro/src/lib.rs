//! MicroGate services: login verification, role list, cluster recommendation and gate auth.
//!
//! The MicroGate is a Phonest TCP channel (default port 20000) carrying `MsRequest`
//! frames whose parameters are MessagePack. Before sign-in only `LoginService.verifySdk`
//! and `PhonestGate.bind` are admitted, mirroring the original server's admission table.

pub mod equipment;
pub mod gate_auth;
pub mod mail;
pub mod msgpack;
pub mod rank;
pub mod secret;
pub mod services;
pub mod social;

pub use gate_auth::GateAuthRegistry;
pub use mail::{MailAttachment, MailContentParam, MailService, MAIL_SERVICE};
pub use social::{ActiveRole, ActiveRoles, PushHub, SocialState};

pub use services::{
    spawn_micro_gate, ClusterConfig, MicroConnection, MicroGateState, MicroRouter, MicroService,
    MicroServiceState, MicroSessionData,
};

#[derive(Debug, thiserror::Error)]
pub enum MicroError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("database: {0}")]
    Db(#[from] ro3_db::DbError),
    #[error("protocol: {0}")]
    Protocol(&'static str),
}
