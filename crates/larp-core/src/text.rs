//! Text files players write in.
use std::path::Path;

/// What stands in the file, whichever way an editor wrote it down.
pub fn read(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let wide = |read: fn([u8; 2]) -> u16| String::from_utf16_lossy(&bytes[2..].as_chunks().0.iter().map(|&two| read(two)).collect::<Vec<_>>());
    Ok(match bytes[..] {
        [0xFF, 0xFE, ..] => wide(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => wide(u16::from_be_bytes),
        // (Neither is it UTF-8: one byte for each letter, as Windows' older programs write.)
        _ => String::from_utf8(bytes).unwrap_or_else(|e| e.into_bytes().into_iter().map(char::from).collect()),
    })
}

#[cfg(test)]
mod tests {
    use super::read;
    use crate::Scratch;

    #[test]
    fn whichever_way_it_was_written() {
        let folder = Scratch::new("text");
        let file = folder.0.join("a.ini");
        let says = |bytes: &[u8]| {
            std::fs::write(&file, bytes).unwrap();
            read(&file).unwrap()
        };
        let wide: Vec<u16> = "größe = 1".encode_utf16().collect();
        assert_eq!(says("größe = 1".as_bytes()), "größe = 1");
        assert_eq!(says(b"gr\xF6\xDFe = 1"), "größe = 1");
        assert_eq!(says(&[vec![0xFF, 0xFE], wide.iter().flat_map(|c| c.to_le_bytes()).collect()].concat()), "größe = 1");
        assert_eq!(says(&[vec![0xFE, 0xFF], wide.iter().flat_map(|c| c.to_be_bytes()).collect()].concat()), "größe = 1");
        assert_eq!(says(b""), "");
        assert_eq!(read(&folder.0.join("b.ini")).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    }
}
