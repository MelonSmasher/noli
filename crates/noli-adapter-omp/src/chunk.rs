//! Reassembly of OMP protocol 2 `rpc_chunk` frames (OMP-RPC-REFERENCE.md
//! section 2). OMP splits a logical frame larger than 1 MiB into base64 chunks;
//! the rules below are the reference decoder's.

use serde_json::Value;

const MAX_CHUNK_ID_CHARS: usize = 128;
const MIN_COUNT: u64 = 2;
const MAX_COUNT: u64 = 256;
const MIN_BYTE_LENGTH: u64 = 1_048_576;
const MAX_BYTE_LENGTH: u64 = 67_108_864;
const MAX_CHUNK_BYTES: usize = 262_144;

#[derive(Debug, Default)]
pub(crate) struct ChunkDecoder {
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    id: String,
    count: u64,
    byte_length: u64,
    next: u64,
    bytes: Vec<u8>,
}

impl ChunkDecoder {
    /// Drops a half-received sequence. Returns true if there was one: an
    /// ordinary frame arrived in the middle of it, which the protocol forbids.
    pub(crate) fn interrupt(&mut self) -> bool {
        self.pending.take().is_some()
    }

    /// Feeds one `rpc_chunk` frame. Returns the logical frame once its last
    /// chunk arrives. On error the sequence is dropped.
    pub(crate) fn push(&mut self, frame: &Value) -> Result<Option<Value>, String> {
        let result = self.accept(frame);
        if result.is_err() {
            self.pending = None;
        }
        result
    }

    fn accept(&mut self, frame: &Value) -> Result<Option<Value>, String> {
        let id = frame
            .get("chunkId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.chars().count() <= MAX_CHUNK_ID_CHARS)
            .ok_or("rpc_chunk has an invalid chunkId")?;
        let field = |key: &str| {
            frame
                .get(key)
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("rpc_chunk has an invalid {key}"))
        };
        let index = field("index")?;
        let count = field("count")?;
        let byte_length = field("byteLength")?;
        if !(MIN_COUNT..=MAX_COUNT).contains(&count) || index >= count {
            return Err(format!(
                "rpc_chunk index {index} / count {count} out of range"
            ));
        }
        if !(MIN_BYTE_LENGTH..=MAX_BYTE_LENGTH).contains(&byte_length) {
            return Err(format!("rpc_chunk byteLength {byte_length} out of range"));
        }
        let data = frame
            .get("data")
            .and_then(Value::as_str)
            .and_then(|d| decode_base64(d.as_bytes()))
            .filter(|d| !d.is_empty() && d.len() <= MAX_CHUNK_BYTES)
            .ok_or("rpc_chunk data is not canonical base64 of 1 to 262144 bytes")?;

        let pending = match self.pending.as_mut() {
            None if index == 0 => self.pending.insert(Pending {
                id: id.to_owned(),
                count,
                byte_length,
                next: 0,
                // Bounded above by MAX_BYTE_LENGTH.
                bytes: Vec::with_capacity(usize::try_from(byte_length).unwrap_or(0)),
            }),
            None => return Err(format!("rpc_chunk sequence {id} starts at index {index}")),
            Some(p) if p.id == id && p.count == count && p.byte_length == byte_length => p,
            Some(p) => {
                return Err(format!(
                    "rpc_chunk {id} interrupts unfinished sequence {}",
                    p.id
                ));
            }
        };
        if index != pending.next {
            return Err(format!(
                "rpc_chunk {id} index {index}, expected {}",
                pending.next
            ));
        }
        pending.bytes.extend_from_slice(&data);
        pending.next += 1;
        let received = pending.bytes.len() as u64;
        if received > byte_length {
            return Err(format!("rpc_chunk {id} exceeds byteLength {byte_length}"));
        }
        if pending.next < count {
            return Ok(None);
        }
        if received != byte_length {
            return Err(format!(
                "rpc_chunk {id} carried {received} bytes, expected {byte_length}"
            ));
        }
        let Some(done) = self.pending.take() else {
            return Err("rpc_chunk sequence vanished".into());
        };
        let text = String::from_utf8(done.bytes)
            .map_err(|e| format!("rpc_chunk {id} is not UTF-8: {e}"))?;
        match serde_json::from_str::<Value>(&text) {
            Ok(value @ Value::Object(_)) => Ok(Some(value)),
            Ok(_) => Err(format!("rpc_chunk {id} is not a JSON object")),
            Err(e) => Err(format!("rpc_chunk {id} is not JSON: {e}")),
        }
    }
}

fn sextet(c: u8) -> Option<u32> {
    let v = match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    };
    Some(u32::from(v))
}

/// Strict, canonical standard base64: padded, no whitespace, zero pad bits.
fn decode_base64(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() || !input.len().is_multiple_of(4) {
        return None;
    }
    let quads = input.len() / 4;
    let mut out = Vec::with_capacity(quads * 3);
    for (i, quad) in input.as_chunks::<4>().0.iter().enumerate() {
        let pad = if i + 1 == quads {
            quad.iter().rev().take_while(|&&c| c == b'=').count()
        } else {
            0
        };
        if pad > 2 {
            return None;
        }
        let mut v = 0u32;
        for &c in &quad[..4 - pad] {
            v = (v << 6) | sextet(c)?;
        }
        let [_, b0, b1, b2] = v.to_be_bytes();
        match pad {
            0 => out.extend_from_slice(&[b0, b1, b2]),
            // 3 sextets = 18 bits: 16 data bits, 2 zero pad bits.
            1 if v & 0b11 == 0 => {
                let [_, _, c0, c1] = (v >> 2).to_be_bytes();
                out.extend_from_slice(&[c0, c1]);
            }
            // 2 sextets = 12 bits: 8 data bits, 4 zero pad bits.
            2 if v & 0b1111 == 0 => {
                let [_, _, _, c0] = (v >> 4).to_be_bytes();
                out.push(c0);
            }
            _ => return None,
        }
    }
    Some(out)
}
