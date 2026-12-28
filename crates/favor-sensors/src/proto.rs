//! The few protobuf messages of the Snapdragon Sensor Core, written and read by hand.

/// Identifies one sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suid {
    pub low: u64,
    pub high: u64,
}

/// The sensor that knows the others.
pub const LOOKUP: Suid = Suid {
    low: 0xabab_abab_abab_abab,
    high: 0xabab_abab_abab_abab,
};

pub const REQ_ATTRIBUTES: u32 = 1;
pub const EVENT_ATTRIBUTES: u32 = 128;
pub const REQ_DISABLE: u32 = 10;
pub const REQ_SUID: u32 = 512;
pub const REQ_STREAM: u32 = 513;
pub const REQ_ON_CHANGE: u32 = 514;
/// `sns_physical_sensor_oem_config`: what the makers of Xiaomi phones tell their sensors.
pub const REQ_OEM_CONFIG: u32 = 2048;
pub const EVENT_ERROR: u32 = 130;
pub const EVENT_SUID: u32 = 768;
pub const EVENT_PROXIMITY: u32 = 769;
pub const EVENT_DATA: u32 = 1025;
/// What sensors have to say of their own accord, but for the calibration (1022).
pub const EVENTS_OF_SENSOR: std::ops::Range<u32> = 769..1022;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn bytes(out: &mut Vec<u8>, field: u8, data: &[u8]) {
    out.push(field << 3 | 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

/// `sns_client_request_msg`: `msg_id` with `payload` to `suid`, for the main processor. `wake`: the
/// answer is worth waking a sleeping device for.
pub fn request(suid: Suid, msg_id: u32, payload: &[u8], wake: bool) -> Vec<u8> {
    let mut id = vec![1 << 3 | 1];
    id.extend_from_slice(&suid.low.to_le_bytes());
    id.push(2 << 3 | 1);
    id.extend_from_slice(&suid.high.to_le_bytes());
    let mut out = Vec::new();
    bytes(&mut out, 1, &id);
    out.push(2 << 3 | 5);
    out.extend_from_slice(&msg_id.to_le_bytes());
    bytes(&mut out, 3, &[1 << 3, 1, 2 << 3, u8::from(!wake)]);
    let mut inner = Vec::new();
    if !payload.is_empty() {
        bytes(&mut inner, 2, payload);
    }
    bytes(&mut out, 4, &inner);
    out
}

/// Asks for the sensors of `data_type`, and to be told when one appears later.
pub fn suid_request(data_type: &str) -> Vec<u8> {
    let mut p = Vec::new();
    bytes(&mut p, 1, data_type.as_bytes());
    p.extend_from_slice(&[2 << 3, 1]);
    p
}

/// The brightness of the screen as its panel got it (DCS 0x51): type 5, the value in field 9.
pub fn screen_brightness(value: u32) -> Vec<u8> {
    let mut p = vec![1 << 3, 5, 9 << 3];
    varint(&mut p, value.into());
    p
}

/// `sns_std_sensor_config`: readings per second.
pub fn stream_config(rate: f32) -> Vec<u8> {
    let mut p = vec![1 << 3 | 5];
    p.extend_from_slice(&rate.to_le_bytes());
    p
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Value<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

/// The fields of a message; ends at the first thing that is not one.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = (u64, Value<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let key = self.varint()?;
        let value = match key & 7 {
            0 => Value::Number(self.varint()?),
            1 => Value::Number(u64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            2 => {
                let n = usize::try_from(self.varint()?).ok()?;
                Value::Bytes(self.take(n)?)
            }
            5 => Value::Number(u64::from(u32::from_le_bytes(
                self.take(4)?.try_into().ok()?,
            ))),
            _ => return None,
        };
        Some((key >> 3, value))
    }
}

fn suid(data: &[u8]) -> Option<Suid> {
    let (mut low, mut high) = (None, None);
    for f in Fields(data) {
        match f {
            (1, Value::Number(v)) => low = Some(v),
            (2, Value::Number(v)) => high = Some(v),
            _ => {}
        }
    }
    Some(Suid {
        low: low?,
        high: high?,
    })
}

/// Calls `each` with the sensor, message id and payload of every event in a `sns_client_event_msg`.
pub fn events(data: &[u8], mut each: impl FnMut(Suid, u32, &[u8])) {
    let from = Fields(data).find_map(|f| match f {
        (1, Value::Bytes(b)) => suid(b),
        _ => None,
    });
    let Some(from) = from else { return };
    for f in Fields(data) {
        let (2, Value::Bytes(event)) = f else {
            continue;
        };
        let (mut id, mut payload) = (0, &[][..]);
        for f in Fields(event) {
            match f {
                (1, Value::Number(v)) => id = v as u32,
                (3, Value::Bytes(b)) => payload = b,
                _ => {}
            }
        }
        each(from, id, payload);
    }
}

/// `sns_suid_event`: the data type and its sensors.
pub fn suid_event(data: &[u8]) -> (String, Vec<Suid>) {
    let (mut name, mut found) = (String::new(), Vec::new());
    for f in Fields(data) {
        match f {
            (1, Value::Bytes(b)) => name = String::from_utf8_lossy(b).into_owned(),
            (2, Value::Bytes(b)) => found.extend(suid(b)),
            _ => {}
        }
    }
    (name, found)
}

/// `sns_std_sensor_event`: the readings.
pub fn readings(data: &[u8]) -> Vec<f32> {
    let mut out = Vec::new();
    for f in Fields(data) {
        match f {
            (1, Value::Bytes(b)) => out.extend(
                b.chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
            ),
            (1, Value::Number(v)) => out.push(f32::from_bits(v as u32)),
            _ => {}
        }
    }
    out
}

/// `sns_std_attr_event`: the words among the attributes (name, maker, type).
pub fn words(data: &[u8]) -> Vec<String> {
    fn inner<'a>(data: &'a [u8], field: u64) -> impl Iterator<Item = &'a [u8]> {
        Fields(data).filter_map(move |f| match f {
            (n, Value::Bytes(b)) if n == field => Some(b),
            _ => None,
        })
    }
    let values = inner(data, 1).flat_map(|a| inner(a, 2)).flat_map(|v| inner(v, 1));
    let words = values.flat_map(|v| inner(v, 2)).map(|w| String::from_utf8_lossy(w));
    words.map(|w| w.trim_end_matches('\0').to_string()).filter(|w| !w.is_empty()).collect()
}

/// `sns_proximity_event`: whether something is near.
pub fn near(data: &[u8]) -> bool {
    Fields(data).any(|f| f == (1, Value::Number(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brightness_as_the_maker_sends_it() {
        assert_eq!(screen_brightness(205), [8, 5, 72, 0xcd, 1]);
        assert_eq!(screen_brightness(0), [8, 5, 72, 0]);
    }

    #[test]
    fn a_name_among_the_attributes() {
        // One attribute (1): id (1), value (2) with a list (1) of words (2).
        let word = b"TMD3719ALSPRX\0";
        let mut one = Vec::new();
        bytes(&mut one, 2, word);
        let mut list = Vec::new();
        bytes(&mut list, 1, &one);
        let mut attribute = vec![8, 0];
        bytes(&mut attribute, 2, &list);
        let mut all = Vec::new();
        bytes(&mut all, 1, &attribute);
        assert_eq!(words(&all), ["TMD3719ALSPRX"]);
        assert!(words(&[0xff, 3]).is_empty());
    }

    #[test]
    fn a_request_reads_back() {
        let sensor = Suid {
            low: 1,
            high: u64::MAX,
        };
        let msg = request(sensor, REQ_SUID, &suid_request("accel"), false);
        let fields: Vec<_> = Fields(&msg).collect();
        assert_eq!(fields.len(), 4);
        assert!(matches!(fields[0], (1, Value::Bytes(b)) if suid(b) == Some(sensor)));
        assert_eq!(fields[1], (2, Value::Number(512)));
        let (4, Value::Bytes(inner)) = fields[3] else {
            panic!()
        };
        let Some((2, Value::Bytes(payload))) = Fields(inner).next() else {
            panic!()
        };
        assert_eq!(suid_event(payload).0, "accel");
        // Delivery: 1 leaves a sleeping processor alone, 0 wakes it.
        assert_eq!(fields[2], (3, Value::Bytes(&[8, 1, 16, 1])));
        let msg = request(sensor, REQ_ON_CHANGE, &[], true);
        assert_eq!(Fields(&msg).nth(2), Some((3, Value::Bytes(&[8, 1, 16, 0]))));
    }

    #[test]
    fn an_event_gives_its_readings() {
        let mut values = Vec::new();
        for v in [0.5f32, -9.8, 1.0] {
            values.extend_from_slice(&v.to_le_bytes());
        }
        let mut data = Vec::new();
        bytes(&mut data, 1, &values);
        let mut event = vec![1 << 3 | 5];
        event.extend_from_slice(&EVENT_DATA.to_le_bytes());
        event.push(2 << 3 | 1);
        event.extend_from_slice(&7u64.to_le_bytes());
        bytes(&mut event, 3, &data);
        // The sensor's id is laid out as in a request.
        let head = request(LOOKUP, 0, &[], false);
        let mut msg = head[..2 + 18].to_vec();
        bytes(&mut msg, 2, &event);
        let mut seen = Vec::new();
        events(&msg, |from, id, payload| {
            seen.push((from, id, readings(payload)))
        });
        assert_eq!(seen, [(LOOKUP, EVENT_DATA, vec![0.5, -9.8, 1.0])]);
    }

    #[test]
    fn a_torn_message_ends_quietly() {
        let msg = request(LOOKUP, REQ_SUID, &suid_request("accel"), false);
        for n in 0..msg.len() {
            events(&msg[..n], |_, _, _| {});
            assert!(Fields(&msg[..n]).count() <= 4);
        }
        assert_eq!(Fields(&[0xff; 32]).count(), 0);
    }
}
