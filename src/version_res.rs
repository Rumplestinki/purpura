//! Recurso de versión de Windows (`VS_VERSIONINFO`) del ejecutable. Lo escribe `build.rs` y lo
//! leen Propiedades, el Administrador de tareas y la propia Purpura al comparar su versión con
//! la de una copia ya instalada.

/// `VS_FIXEDFILEINFO.dwSignature`.
const FIXED_SIGNATURE: u32 = 0xFEEF_04BD;
/// `VS_FIXEDFILEINFO.dwStrucVersion` (1.0).
const FIXED_STRUC_VERSION: u32 = 0x0001_0000;
/// Todos los indicadores de `dwFileFlags` son significativos (`VS_FFI_FILEFLAGSMASK`).
const FILE_FLAGS_MASK: u32 = 0x3F;
/// `VOS_NT_WINDOWS32`.
const FILE_OS: u32 = 0x0004_0004;
/// `VFT_APP`.
const FILE_TYPE_APP: u32 = 1;
/// Inglés (EE. UU.) en Unicode (código de página 1200), como pone rc.exe.
const TRANSLATION: [u16; 2] = [0x0409, 0x04B0];
const STRING_TABLE: &str = "040904B0";
/// `wType` de un bloque con texto o sin valor; los binarios llevan 0.
const TYPE_TEXT: u16 = 1;
const TYPE_BINARY: u16 = 0;
/// Autor y aviso de copyright, los mismos que en `LICENSE`.
const COMPANY: &str = "Enrique Mtz";
const COPYRIGHT: &str = "Copyright (c) 2026 Enrique Mtz. Licencia MIT.";
const DESCRIPTION: &str = "Purpura";

enum Value {
    Empty,
    Binary(Vec<u8>),
    Text(String),
}

struct Block {
    key: &'static str,
    value: Value,
    children: Vec<Block>,
}

fn utf16z(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn pad4(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// Bloque con su cabecera (`wLength`, `wValueLength`, `wType`), la clave, el valor y los
/// hijos, cada uno alineado a 4 bytes. `wLength` no cuenta el relleno final.
fn encode(block: &Block) -> Vec<u8> {
    let (value_len, kind, value) = match &block.value {
        Value::Empty => (0, TYPE_TEXT, Vec::new()),
        Value::Binary(bytes) => (bytes.len(), TYPE_BINARY, bytes.clone()),
        Value::Text(text) => (text.encode_utf16().count() + 1, TYPE_TEXT, utf16z(text)),
    };
    let mut out = vec![0, 0];
    out.extend_from_slice(&(value_len as u16).to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&utf16z(block.key));
    pad4(&mut out);
    out.extend_from_slice(&value);
    for child in &block.children {
        pad4(&mut out);
        out.extend_from_slice(&encode(child));
    }
    let len = out.len() as u16;
    out[..2].copy_from_slice(&len.to_le_bytes());
    out
}

fn fixed_file_info(major: u16, minor: u16, patch: u16) -> Vec<u8> {
    let ms = (u32::from(major) << 16) | u32::from(minor);
    let ls = u32::from(patch) << 16;
    [
        FIXED_SIGNATURE,
        FIXED_STRUC_VERSION,
        ms,
        ls,
        ms,
        ls,
        FILE_FLAGS_MASK,
        0,
        FILE_OS,
        FILE_TYPE_APP,
        0,
        0,
        0,
    ]
    .iter()
    .flat_map(|v| v.to_le_bytes())
    .collect()
}

fn text(key: &'static str, value: &str) -> Block {
    Block {
        key,
        value: Value::Text(value.to_string()),
        children: Vec::new(),
    }
}

/// Datos del recurso `VS_VERSIONINFO` para la versión `major.minor.patch`.
pub fn version_info(major: u16, minor: u16, patch: u16) -> Vec<u8> {
    let version = format!("{major}.{minor}.{patch}");
    let strings = Block {
        key: STRING_TABLE,
        value: Value::Empty,
        children: vec![
            text("CompanyName", COMPANY),
            // El Administrador de tareas enseña la descripción como nombre del proceso.
            text("FileDescription", DESCRIPTION),
            text("FileVersion", &version),
            text("InternalName", "purpura"),
            text("LegalCopyright", COPYRIGHT),
            text("OriginalFilename", "Purpura.exe"),
            text("ProductName", "Purpura"),
            text("ProductVersion", &version),
        ],
    };
    let translation = Block {
        key: "Translation",
        value: Value::Binary(TRANSLATION.iter().flat_map(|v| v.to_le_bytes()).collect()),
        children: Vec::new(),
    };
    let root = Block {
        key: "VS_VERSION_INFO",
        value: Value::Binary(fixed_file_info(major, minor, patch)),
        children: vec![
            Block {
                key: "StringFileInfo",
                value: Value::Empty,
                children: vec![strings],
            },
            Block {
                key: "VarFileInfo",
                value: Value::Empty,
                children: vec![translation],
            },
        ],
    };
    encode(&root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16_at(data: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([data[at], data[at + 1]])
    }

    fn u32_at(data: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
    }

    #[test]
    fn version_block_has_fixed_info_aligned_after_the_key() {
        let data = version_info(0, 7, 12);
        assert_eq!(usize::from(u16_at(&data, 0)), data.len(), "wLength");
        assert_eq!(u16_at(&data, 2), 52, "VS_FIXEDFILEINFO mide 52 bytes");
        assert_eq!(u16_at(&data, 4), TYPE_BINARY);
        // 6 de cabecera + "VS_VERSION_INFO\0" en UTF-16 (32) = 38, alineado a 40.
        let fixed = 40;
        assert_eq!(u32_at(&data, fixed), FIXED_SIGNATURE);
        assert_eq!(u32_at(&data, fixed + 8), 7, "dwFileVersionMS = 0.7");
        assert_eq!(
            u32_at(&data, fixed + 12),
            12 << 16,
            "dwFileVersionLS = 12.0"
        );
    }

    #[test]
    fn version_block_carries_readable_strings() {
        let data = version_info(1, 2, 3);
        let wide: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let text = String::from_utf16_lossy(&wide);
        for needle in [
            "StringFileInfo",
            "040904B0",
            "CompanyName",
            COMPANY,
            "FileDescription",
            "InternalName",
            "LegalCopyright",
            COPYRIGHT,
            "OriginalFilename",
            "Purpura.exe",
            "ProductName",
            "ProductVersion",
            "1.2.3",
            "Translation",
        ] {
            assert!(text.contains(needle), "falta {needle}");
        }
    }

    #[test]
    fn text_values_count_utf16_units_with_terminator() {
        let block = encode(&text("FileVersion", "1.2.3"));
        assert_eq!(u16_at(&block, 2), 6, "«1.2.3» + terminador");
        assert_eq!(u16_at(&block, 4), TYPE_TEXT);
        assert_eq!(block.len() % 2, 0);
    }
}
