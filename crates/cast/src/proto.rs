//! CASTV2 wire format: 4-byte big-endian length followed by a protobuf `CastMessage`.

use prost::Message;
use serde_json::Value;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
pub const SENDER: &str = "sender-0";
pub const RECEIVER: &str = "receiver-0";

/// Cast messages are limited to 64 KiB by the protocol.
const MAX_FRAME: usize = 64 * 1024;

#[derive(Clone, PartialEq, Message)]
pub struct CastMessage {
    #[prost(int32, required, tag = "1")]
    pub protocol_version: i32,
    #[prost(string, required, tag = "2")]
    pub source_id: String,
    #[prost(string, required, tag = "3")]
    pub destination_id: String,
    #[prost(string, required, tag = "4")]
    pub namespace: String,
    #[prost(int32, required, tag = "5")]
    pub payload_type: i32,
    #[prost(string, optional, tag = "6")]
    pub payload_utf8: Option<String>,
    #[prost(bytes = "vec", optional, tag = "7")]
    pub payload_binary: Option<Vec<u8>>,
}

impl CastMessage {
    pub fn json(source: &str, destination: &str, namespace: &str, payload: &Value) -> Self {
        Self {
            protocol_version: 0, // CASTV2_1_0
            source_id: source.into(),
            destination_id: destination.into(),
            namespace: namespace.into(),
            payload_type: 0, // STRING
            payload_utf8: Some(payload.to_string()),
            payload_binary: None,
        }
    }

    /// The JSON payload, or `Value::Null` for binary or malformed payloads.
    pub fn payload(&self) -> Value {
        self.payload_utf8
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null)
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, msg: &CastMessage) -> io::Result<()> {
    let body = msg.encode_to_vec();
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    w.write_all(&frame).await?;
    w.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<CastMessage> {
    let len = r.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes"),
        ));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).await?;
    CastMessage::decode(body.as_slice()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_like_the_reference_protobuf() {
        let mut msg = CastMessage::json("a", "b", "c", &json!(1));
        msg.payload_utf8 = Some("d".into());
        let expected = [
            0x08, 0x00, 0x12, 1, b'a', 0x1a, 1, b'b', 0x22, 1, b'c', 0x28, 0x00, 0x32, 1, b'd',
        ];
        assert_eq!(msg.encode_to_vec(), expected);
    }

    #[tokio::test]
    async fn frames_round_trip() {
        let msg = CastMessage::json(
            SENDER,
            RECEIVER,
            NS_RECEIVER,
            &json!({"type": "GET_STATUS"}),
        );
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).await.unwrap();
        assert_eq!(
            u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize,
            buf.len() - 4
        );
        let back = read_frame(&mut buf.as_slice()).await.unwrap();
        assert_eq!(back, msg);
        assert_eq!(back.payload()["type"], "GET_STATUS");
    }

    #[tokio::test]
    async fn rejects_oversized_frames() {
        let frame = ((MAX_FRAME + 1) as u32).to_be_bytes();
        let err = read_frame(&mut frame.as_slice()).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
