//! Generated protobuf bindings for the RO3 client wire protocol.
//!
//! The `.proto` files under `proto/` are the protocol definitions shipped with the RO3
//! client (Phonest gate framing and the `romsg` game messages). `build.rs` compiles them
//! with the vendored `protoc`, so building does not require a system protobuf install.

#![allow(clippy::all)]
#![allow(rustdoc::all)]

/// Phonest gate protocol: `EncryptToken`, `EncryptKey`, `ConnectServerReq`, `EntityMessage`,
/// `MsRequest`/`MsResponse`, and the gate RPC index table.
pub mod phonest {
    include!(concat!(env!("OUT_DIR"), "/phonest.proto.rs"));
}

/// Game messages (`romsg`), addressed by the numeric ids in `NW_Helper_PBDefine`.
pub mod romsg {
    include!(concat!(env!("OUT_DIR"), "/romsg.rs"));
}

/// Auxiliary packages referenced by the game messages.
pub mod ez {
    include!(concat!(env!("OUT_DIR"), "/ez.rs"));
}

pub mod map_proto {
    include!(concat!(env!("OUT_DIR"), "/map_proto.rs"));
}

pub mod tencent_im {
    include!(concat!(env!("OUT_DIR"), "/tencent.im.rs"));
}

pub mod clientromsg {
    include!(concat!(env!("OUT_DIR"), "/clientromsg.rs"));
}

pub mod ezmsg {
    include!(concat!(env!("OUT_DIR"), "/ezmsg.rs"));
}
