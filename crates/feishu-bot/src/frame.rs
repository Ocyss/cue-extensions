//! Zero-dependency Protobuf wire codec for Feishu WebSocket `pbbp2.Frame`.

#[derive(Debug, Clone, Default)]
pub struct PbHeader {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Default)]
pub struct PbFrame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<PbHeader>,
    pub payload_encoding: String,
    pub payload_type: String,
    pub payload: Vec<u8>,
    pub log_id_new: String,
}

impl PbFrame {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 64);
        if self.seq_id != 0 {
            encode_varint_field(&mut out, 1, self.seq_id);
        }
        if self.log_id != 0 {
            encode_varint_field(&mut out, 2, self.log_id);
        }
        if self.service != 0 {
            encode_varint_field(&mut out, 3, self.service as i64 as u64);
        }
        if self.method != 0 {
            encode_varint_field(&mut out, 4, self.method as i64 as u64);
        }
        for h in &self.headers {
            let mut hb = Vec::with_capacity(h.key.len() + h.value.len() + 8);
            if !h.key.is_empty() {
                encode_bytes_field(&mut hb, 1, h.key.as_bytes());
            }
            if !h.value.is_empty() {
                encode_bytes_field(&mut hb, 2, h.value.as_bytes());
            }
            encode_bytes_field(&mut out, 5, &hb);
        }
        if !self.payload_encoding.is_empty() {
            encode_bytes_field(&mut out, 6, self.payload_encoding.as_bytes());
        }
        if !self.payload_type.is_empty() {
            encode_bytes_field(&mut out, 7, self.payload_type.as_bytes());
        }
        if !self.payload.is_empty() {
            encode_bytes_field(&mut out, 8, &self.payload);
        }
        if !self.log_id_new.is_empty() {
            encode_bytes_field(&mut out, 9, self.log_id_new.as_bytes());
        }
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self, &'static str> {
        let mut frame = Self::default();
        let mut idx = 0;
        while idx < data.len() {
            let tag = read_varint(data, &mut idx)?;
            let field = tag >> 3;
            let wire = tag & 0x07;
            match (field, wire) {
                (1, 0) => frame.seq_id = read_varint(data, &mut idx)?,
                (2, 0) => frame.log_id = read_varint(data, &mut idx)?,
                (3, 0) => frame.service = read_varint(data, &mut idx)? as i32,
                (4, 0) => frame.method = read_varint(data, &mut idx)? as i32,
                (5, 2) => {
                    let bytes = read_len_delimited(data, &mut idx)?;
                    frame.headers.push(decode_header(bytes)?);
                }
                (6, 2) => {
                    let bytes = read_len_delimited(data, &mut idx)?;
                    frame.payload_encoding = String::from_utf8_lossy(bytes).into_owned();
                }
                (7, 2) => {
                    let bytes = read_len_delimited(data, &mut idx)?;
                    frame.payload_type = String::from_utf8_lossy(bytes).into_owned();
                }
                (8, 2) => {
                    let bytes = read_len_delimited(data, &mut idx)?;
                    frame.payload = bytes.to_vec();
                }
                (9, 2) => {
                    let bytes = read_len_delimited(data, &mut idx)?;
                    frame.log_id_new = String::from_utf8_lossy(bytes).into_owned();
                }
                (_, w) => skip_field(data, &mut idx, w)?,
            }
        }
        Ok(frame)
    }
}

fn decode_header(data: &[u8]) -> Result<PbHeader, &'static str> {
    let mut header = PbHeader::default();
    let mut idx = 0;
    while idx < data.len() {
        let tag = read_varint(data, &mut idx)?;
        let field = tag >> 3;
        let wire = tag & 0x07;
        match (field, wire) {
            (1, 2) => {
                let b = read_len_delimited(data, &mut idx)?;
                header.key = String::from_utf8_lossy(b).into_owned();
            }
            (2, 2) => {
                let b = read_len_delimited(data, &mut idx)?;
                header.value = String::from_utf8_lossy(b).into_owned();
            }
            (_, w) => skip_field(data, &mut idx, w)?,
        }
    }
    Ok(header)
}

fn encode_varint_field(out: &mut Vec<u8>, field: u32, val: u64) {
    write_varint(out, u64::from(field << 3));
    write_varint(out, val);
}

fn encode_bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    write_varint(out, u64::from((field << 3) | 2));
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn read_varint(data: &[u8], idx: &mut usize) -> Result<u64, &'static str> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *idx < data.len() {
        let b = data[*idx];
        *idx += 1;
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 64 {
            return Err("varint overflow");
        }
    }
    Err("unexpected EOF in varint")
}

fn read_len_delimited<'a>(data: &'a [u8], idx: &mut usize) -> Result<&'a [u8], &'static str> {
    let len = read_varint(data, idx)? as usize;
    let end = idx.checked_add(len).ok_or("length overflow")?;
    if end > data.len() {
        return Err("unexpected EOF in length-delimited field");
    }
    let slice = &data[*idx..end];
    *idx = end;
    Ok(slice)
}

fn skip_field(data: &[u8], idx: &mut usize, wire: u64) -> Result<(), &'static str> {
    match wire {
        0 => {
            let _ = read_varint(data, idx)?;
            Ok(())
        }
        1 => {
            *idx = idx.checked_add(8).filter(|&e| e <= data.len()).ok_or("eof")?;
            Ok(())
        }
        2 => {
            let _ = read_len_delimited(data, idx)?;
            Ok(())
        }
        5 => {
            *idx = idx.checked_add(4).filter(|&e| e <= data.len()).ok_or("eof")?;
            Ok(())
        }
        _ => Err("unsupported wire type"),
    }
}
