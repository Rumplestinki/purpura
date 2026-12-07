//! Pone el icono de Purpura en el .exe (Explorador, accesos directos, barra de tareas). Se
//! dibuja con el mismo código que el de la ventana (`src/icon_art.rs`) y se escribe como
//! recurso de Windows (.res), que el enlazador de MSVC acepta tal cual: no hace falta rc.exe.
//! El mismo .res lleva la versión (`src/version_res.rs`), que Purpura lee para comparar su
//! versión con la de una copia ya instalada, y el manifiesto de aplicación (`RT_MANIFEST`).

#[path = "src/icon_art.rs"]
mod icon_art;
#[path = "src/version_res.rs"]
mod version_res;

use std::path::PathBuf;

/// Tamaños entre los que elige Windows según la vista (lista, iconos grandes, barra…).
const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const RT_MANIFEST: u16 = 24;
/// Inglés (EE. UU.), el idioma que pone rc.exe por defecto.
const LANG: u16 = 0x0409;
/// MOVEABLE | DISCARDABLE (iconos) y además PURE (grupo), como rc.exe.
const ICON_FLAGS: u16 = 0x1010;
const GROUP_FLAGS: u16 = 0x1030;
/// MOVEABLE | PURE, como pone rc.exe al recurso de versión.
const VERSION_FLAGS: u16 = 0x0030;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon_art.rs");
    println!("cargo:rerun-if-changed=src/version_res.rs");
    // La versión sale de Cargo.toml: al subirla hay que volver a escribir el recurso.
    println!("cargo:rerun-if-changed=Cargo.toml");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" || env != "msvc" {
        return;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo define OUT_DIR"));
    let res = out.join("purpura-icon.res");
    std::fs::write(&res, icon_resources()).expect("escribir el recurso del icono");
    println!("cargo:rustc-link-arg-bins={}", res.display());
}

/// Archivo .res: una entrada vacía (obligatoria), una imagen por tamaño y el grupo que las une.
fn icon_resources() -> Vec<u8> {
    let mut res = Vec::new();
    push_resource(&mut res, 0, 0, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes()); // reservado
    group.extend_from_slice(&1u16.to_le_bytes()); // 1 = icono
    group.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    for (i, &size) in SIZES.iter().enumerate() {
        let id = i as u16 + 1;
        let image = dib(size, &icon_art::render(size));
        let side = if size >= 256 { 0 } else { size as u8 }; // 0 = 256
        group.extend_from_slice(&[side, side, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes()); // planos
        group.extend_from_slice(&32u16.to_le_bytes()); // bits por píxel
        group.extend_from_slice(&(image.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
        push_resource(&mut res, RT_ICON, id, ICON_FLAGS, LANG, &image);
    }
    push_resource(&mut res, RT_GROUP_ICON, 1, GROUP_FLAGS, LANG, &group);
    push_resource(
        &mut res,
        RT_VERSION,
        1,
        VERSION_FLAGS,
        LANG,
        &version_resource(),
    );
    push_resource(&mut res, RT_MANIFEST, 1, VERSION_FLAGS, LANG, MANIFEST_XML);
    res
}

/// Manifiesto de aplicación mínimo: compatibilidad con Windows 8/8.1/10/11 (necesaria para
/// `WS_CHILD | WS_EX_LAYERED` en la capa sobre el vídeo) y `asInvoker`. Sin DPI (lo gestiona
/// `winit`) ni `Common-Controls`.
const MANIFEST_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
    </application>
  </compatibility>
</assembly>
"#;

/// `VS_VERSIONINFO` con la versión de `Cargo.toml`.
fn version_resource() -> Vec<u8> {
    let part = |name: &str| -> u16 {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .expect("cargo define la versión del paquete")
    };
    version_res::version_info(
        part("CARGO_PKG_VERSION_MAJOR"),
        part("CARGO_PKG_VERSION_MINOR"),
        part("CARGO_PKG_VERSION_PATCH"),
    )
}

/// Una entrada del .res: cabecera de 32 bytes (tipo y nombre numéricos) y los datos,
/// alineados a 4 bytes.
fn push_resource(res: &mut Vec<u8>, kind: u16, id: u16, flags: u16, lang: u16, data: &[u8]) {
    res.extend_from_slice(&(data.len() as u32).to_le_bytes());
    res.extend_from_slice(&32u32.to_le_bytes());
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&kind.to_le_bytes());
    res.extend_from_slice(&[0xFF, 0xFF]);
    res.extend_from_slice(&id.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // versión de los datos
    res.extend_from_slice(&flags.to_le_bytes());
    res.extend_from_slice(&lang.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes()); // versión
    res.extend_from_slice(&0u32.to_le_bytes()); // características
    res.extend_from_slice(data);
    res.resize(res.len().next_multiple_of(4), 0);
}

/// Imagen de icono en formato DIB de 32 bits: cabecera, píxeles BGRA de abajo arriba y la
/// máscara de 1 bit (1 = transparente) que aún piden las versiones antiguas.
fn dib(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mask_row = size.div_ceil(32) * 4;
    let pixels = size * size * 4;
    let mut out = Vec::with_capacity((40 + pixels + mask_row * size) as usize);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&(2 * size as i32).to_le_bytes()); // color + máscara
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // sin comprimir
    out.extend_from_slice(&(pixels + mask_row * size).to_le_bytes());
    out.extend_from_slice(&[0; 16]); // resolución y paleta
    let px = |x: u32, y: u32| &rgba[((y * size + x) * 4) as usize..][..4];
    for y in (0..size).rev() {
        for x in 0..size {
            let p = px(x, y);
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    for y in (0..size).rev() {
        let mut row = vec![0u8; mask_row as usize];
        for x in 0..size {
            if px(x, y)[3] == 0 {
                row[(x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }
    out
}
