//! What the mod reads from a mapped image's headers.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Headers {
    pub time_date_stamp: u32,
    pub size_of_image: u32,
    pub image_base: u64,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Reads a PE32+ image's headers (the first page of a mapped image is
/// enough).
pub fn headers(b: &[u8]) -> Option<Headers> {
    if u16_at(b, 0)? != 0x5A4D {
        return None;
    }
    let nt = u32_at(b, 0x3C)? as usize;
    if u32_at(b, nt)? != 0x0000_4550 {
        return None;
    }
    let file = nt + 4;
    let optional = file + 20;
    if u16_at(b, optional)? != 0x20B {
        return None;
    }
    Some(Headers {
        time_date_stamp: u32_at(b, file + 4)?,
        image_base: u64_at(b, optional + 24)?,
        size_of_image: u32_at(b, optional + 56)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_pe32_plus() {
        let mut b = vec![0u8; 0x200];
        b[0] = b'M';
        b[1] = b'Z';
        b[0x3C] = 0x80;
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x88..0x8C].copy_from_slice(&0x6543_2100u32.to_le_bytes());
        b[0x98..0x9A].copy_from_slice(&0x20Bu16.to_le_bytes());
        b[0xB0..0xB8].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        b[0xD0..0xD4].copy_from_slice(&0x0700_0000u32.to_le_bytes());
        assert_eq!(
            headers(&b),
            Some(Headers { time_date_stamp: 0x6543_2100, size_of_image: 0x0700_0000, image_base: 0x1_4000_0000 })
        );
        b[0x98] = 0x0B;
        b[0x99] = 0x01;
        assert_eq!(headers(&b), None);
        assert_eq!(headers(&[0u8; 4]), None);
    }
}
