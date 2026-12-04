//! Dibujo del icono de Purpura (un rombo violeta con borde lila), sin dependencias: lo usan la
//! app (ventana, bandeja, notificaciones) y `build.rs` (el icono del .exe).

/// Violeta del relleno.
const FILL: [u8; 3] = [139, 92, 246];
/// Lila del borde.
const EDGE: [u8; 3] = [214, 196, 255];

/// Píxeles RGBA (de arriba abajo) de un icono de `size`×`size`, con los bordes suavizados.
/// Mantiene las proporciones del dibujo original de 64 px: 2 px de margen y 4 de borde.
pub fn render(size: u32) -> Vec<u8> {
    let s = size as f32;
    let c = (s - 1.0) / 2.0;
    let outer = c - 2.0 * s / 64.0;
    let inner = c - 6.0 * s / 64.0;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = (x as f32 - c).abs() + (y as f32 - c).abs();
            // Parte del píxel dentro del rombo de «radio» r: los lados son diagonales, así que la
            // distancia real al lado es la diferencia entre √2.
            let cover = |r: f32| ((r - d) / std::f32::consts::SQRT_2 + 0.5).clamp(0.0, 1.0);
            let (alpha, fill) = (cover(outer), cover(inner));
            if alpha <= 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            for i in 0..3 {
                let v = f32::from(EDGE[i]) + (f32::from(FILL[i]) - f32::from(EDGE[i])) * fill;
                out.push(v.round() as u8);
            }
            out.push((alpha * 255.0).round() as u8);
        }
    }
    out
}
