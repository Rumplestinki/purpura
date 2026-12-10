//! `purpura --selftest [canal]`: comprueba de punta a punta que todo funciona en este equipo
//! (Streamlink, mpv por IPC, retroceso, clips locales, chat, emotes, imágenes y la API).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::chat::{self, ChatCmd, ChatEvent};
use crate::config::Config;
use crate::mpv::{Mpv, MpvEvent, MpvOptions};
use crate::streamlink::{self, StreamOpts};
use crate::{auth, emotes, images, paths, secure};

mod account;

/// Canales con mucha probabilidad de estar en directo, por si no se indica ninguno.
const CANDIDATES: &[&str] = &[
    "eslcs",
    "gaules",
    "esl_dota2",
    "pgl",
    "summit1g",
    "caseoh_",
    "kaicenat",
    "ibai",
    "xqc",
];

static OUTPUT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Escribe en la consola (si hay) y acumula para guardar en `logs\selftest.txt`.
fn say(line: impl AsRef<str>) {
    let line = line.as_ref();
    println!("{line}");
    if let Ok(mut out) = OUTPUT.lock() {
        out.push_str(line);
        out.push('\n');
    }
}

struct Report {
    ok: usize,
    failed: usize,
}

impl Report {
    fn check<T>(
        &mut self,
        name: &str,
        result: anyhow::Result<T>,
        detail: impl Fn(&T) -> String,
    ) -> Option<T> {
        match result {
            Ok(v) => {
                self.ok += 1;
                say(format!("  [OK]    {name}: {}", detail(&v)));
                Some(v)
            }
            Err(err) => {
                self.failed += 1;
                say(format!("  [FALLO] {name}: {err:#}"));
                None
            }
        }
    }

    fn skip(&self, name: &str, why: &str) {
        say(format!("  [--]    {name}: omitido ({why})"));
    }
}

pub fn run(channel: Option<String>) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            say(format!("no se pudo crear el runtime: {err}"));
            return 1;
        }
    };
    let handle = rt.handle().clone();
    let failed = rt.block_on(run_async(handle, channel));
    rt.shutdown_timeout(Duration::from_secs(2));
    i32::try_from(failed).unwrap_or(i32::MAX)
}

async fn run_async(rt: tokio::runtime::Handle, channel: Option<String>) -> usize {
    say("Purpura — autodiagnóstico\n");
    let mut r = Report { ok: 0, failed: 0 };
    let cfg = Config::load();
    let http = crate::http_client();

    // 1. Carpetas
    r.check("Carpetas de datos", check_dirs(), |p: &PathBuf| {
        p.display().to_string()
    });

    // 2. DPAPI
    r.check(
        "Cifrado local (DPAPI)",
        secure::protect(b"prueba")
            .and_then(|c| secure::unprotect(&c))
            .and_then(|p| {
                anyhow::ensure!(p == b"prueba", "el texto descifrado no coincide");
                Ok(())
            }),
        |_| "cifra y descifra correctamente".into(),
    );

    // 3-4. Ejecutables
    let sl = streamlink::find_streamlink(&cfg.streamlink_path).context("Streamlink no encontrado");
    let sl = match sl {
        Ok(p) => {
            let v = streamlink::version(&p).await.map(|v| (p.clone(), v));
            r.check("Streamlink", v, |(p, v)| format!("{v} ({})", p.display()))
                .map(|(p, _)| p)
        }
        Err(e) => r.check::<PathBuf>("Streamlink", Err(e), |_| String::new()),
    };
    let mpv_exe = streamlink::find_mpv(&cfg.mpv_path).context("mpv no encontrado");
    let mpv_exe = match mpv_exe {
        Ok(p) => {
            let v = streamlink::version(&p).await.map(|v| (p.clone(), v));
            r.check("mpv", v, |(p, v)| format!("{v} ({})", p.display()))
                .map(|(p, _)| p)
        }
        Err(e) => r.check::<PathBuf>("mpv", Err(e), |_| String::new()),
    };

    let opts = StreamOpts {
        low_latency: true,
        codecs: cfg.codecs.clone(),
    };

    // 5. Canal en directo
    let live = match &sl {
        Some(sl) => {
            let found = find_live(sl, channel.as_deref(), &opts).await;
            r.check("Canal en directo", found, |(c, p)| {
                format!(
                    "{c} — «{}» [{}] calidades: {}",
                    p.title,
                    p.category,
                    p.qualities.join(", ")
                )
            })
        }
        None => {
            r.skip("Canal en directo", "falta Streamlink");
            None
        }
    };

    // 6. Servidor local de Streamlink
    let mut server = None;
    if let (Some(sl), Some((login, _))) = (&sl, &live) {
        let started = start_and_read(sl, login, &opts, &http).await;
        server = r
            .check("Servidor local de Streamlink", started, |(s, n)| {
                format!("{} — {} bytes MPEG-TS recibidos", s.url, n)
            })
            .map(|(s, _)| s);
    } else {
        r.skip("Servidor local de Streamlink", "no hay canal en directo");
    }

    // 7-10. mpv: reproducción, retroceso, clip, atajos
    if let (Some(exe), Some(srv)) = (&mpv_exe, &server) {
        mpv_checks(&mut r, &rt, exe, &srv.url).await;
    } else {
        r.skip("Reproducción con mpv", "falta mpv o el servidor");
    }
    if let Some(mut srv) = server {
        let _ = srv.child.start_kill();
    }

    // 11. Chat
    let room_id = if let Some((login, _)) = &live {
        let res = chat_check(&rt, login).await;
        r.check("Chat IRC (anónimo)", res, |c| {
            format!(
                "room-id {}, unido en {} ms, primer mensaje a los {}, {} mensajes en 15 s, \
                 retraso de entrega mediano {} ms; ejemplo: {}",
                c.room,
                c.joined_ms,
                c.first_ms.map_or("—".into(), |ms| format!("{ms} ms")),
                c.count,
                c.median_delay_ms.map_or("—".into(), |ms| ms.to_string()),
                c.sample
            )
        })
        .map(|c| c.room)
    } else {
        r.skip("Chat IRC", "no hay canal en directo");
        None
    };

    // 12. Emotes
    let global = emotes::fetch_global(&http).await;
    let animated_url = global
        .get("RainTime")
        .or_else(|| global.values().find(|e| e.url.ends_with(".webp")))
        .map(|e| e.url.clone());
    r.check(
        "Emotes globales (7TV/BTTV/FFZ)",
        if global.len() > 50 {
            Ok(global.len())
        } else {
            Err(anyhow!("sólo {} emotes", global.len()))
        },
        |n| format!("{n} emotes"),
    );
    if let Some(id) = &room_id {
        let ch = emotes::fetch_channel(&http, id).await;
        r.check("Emotes del canal", Ok(ch.len()), |n| {
            format!("{n} emotes del canal")
        });
    }

    // 13. Imagen animada
    if let Some(url) = animated_url {
        let res = async {
            let bytes = http
                .get(&url)
                .send()
                .await?
                .error_for_status()?
                .bytes()
                .await?;
            let d = images::decode(&bytes, (128, 64), true)?;
            // El fondo debe quedar transparente (no negro), como en un navegador.
            let img = &d.frames[0].image;
            let clear = img.pixels().filter(|p| p.0[3] < 255).count();
            let pct = clear * 100 / img.pixels().len().max(1);
            anyhow::ensure!(
                pct >= 10,
                "fondo opaco: sólo {pct}% de píxeles transparentes"
            );
            Ok((d.frames.len(), img.dimensions(), pct))
        }
        .await;
        r.check(
            "Emote animado (WebP, transparencia)",
            res,
            |(n, dims, pct)| format!("{n} fotogramas de {dims:?}, {pct}% transparente"),
        );
    }

    // 14. API oficial
    let bundled = auth::bundled_client_id();
    let has_saved_session = auth::load_session().is_some();
    let plan = plan_api_checks(&cfg, bundled.as_deref(), has_saved_session);
    if let Some(client_id) = &plan.device_flow_client_id {
        let res = auth::start_device_flow(&http, client_id, &auth::scopes_for(false)).await;
        r.check("Client ID de Twitch", res, |d| {
            format!("válido (código de prueba {} no usado)", d.user_code)
        });
    } else if !plan.run_account_checks {
        r.skip(
            "API de Twitch (Helix)",
            "sin Client ID configurado; modo invitado",
        );
    } else {
        r.skip(
            "Client ID de Twitch",
            "sin Client ID configurado; se comprueba la sesión guardada",
        );
    }
    if plan.run_account_checks {
        account::run(
            &mut r,
            &rt,
            &http,
            sl.as_deref(),
            &opts,
            cfg.moderation_tools,
        )
        .await;
    }

    say(format!(
        "\nResultado: {} correctas, {} con fallos",
        r.ok, r.failed
    ));
    let path = paths::logs_dir().join("selftest.txt");
    if let Ok(text) = OUTPUT.lock() {
        let _ = std::fs::write(&path, text.as_bytes());
    }
    say(format!("(guardado en {})", path.display()));
    r.failed
}

#[derive(Debug, PartialEq, Eq)]
struct ApiCheckPlan {
    device_flow_client_id: Option<String>,
    run_account_checks: bool,
}

fn plan_api_checks(cfg: &Config, bundled: Option<&str>, has_saved_session: bool) -> ApiCheckPlan {
    let device_flow_client_id = cfg.effective_client_id(bundled);
    let run_account_checks = device_flow_client_id.is_some() || has_saved_session;
    ApiCheckPlan {
        device_flow_client_id,
        run_account_checks,
    }
}

/// MPEG-TS (0x47), TS con metadatos ID3 delante, o fragmentos fMP4/CMAF.
fn looks_like_video(buf: &[u8]) -> bool {
    buf.first() == Some(&0x47)
        || buf.starts_with(b"ID3")
        || buf
            .get(4..8)
            .is_some_and(|b| matches!(b, b"ftyp" | b"styp" | b"moof" | b"sidx"))
}

fn check_dirs() -> anyhow::Result<PathBuf> {
    paths::ensure_all();
    let dir = paths::data_dir();
    let probe = dir.join(".probe");
    std::fs::write(&probe, b"ok")
        .with_context(|| format!("no se puede escribir en {}", dir.display()))?;
    std::fs::remove_file(&probe)?;
    Ok(dir)
}

async fn find_live(
    sl: &std::path::Path,
    channel: Option<&str>,
    opts: &StreamOpts,
) -> anyhow::Result<(String, streamlink::Probe)> {
    let list: Vec<&str> = match channel {
        Some(c) => vec![c],
        None => CANDIDATES.to_vec(),
    };
    for c in list {
        match streamlink::probe(sl, &streamlink::channel_url(c), opts).await {
            Ok(p) => return Ok((c.to_string(), p)),
            Err(e) => say(format!("          ({c}: {e})")),
        }
    }
    bail!("ningún canal de prueba está en directo")
}

async fn start_and_read(
    sl: &std::path::Path,
    login: &str,
    opts: &StreamOpts,
    http: &reqwest::Client,
) -> anyhow::Result<(streamlink::LiveServer, usize)> {
    let server =
        streamlink::start_live_server(sl, &streamlink::channel_url(login), "480p", opts).await?;
    let read = async {
        let mut resp = http.get(&server.url).send().await?.error_for_status()?;
        let mut buf: Vec<u8> = Vec::new();
        while buf.len() < 188 * 50 {
            match resp.chunk().await? {
                Some(chunk) => buf.extend_from_slice(&chunk),
                None => break,
            }
        }
        anyhow::ensure!(
            looks_like_video(&buf),
            "los datos no parecen vídeo (TS/fMP4)"
        );
        Ok::<usize, anyhow::Error>(buf.len())
    };
    let n = tokio::time::timeout(Duration::from_secs(40), read)
        .await
        .map_err(|_| anyhow!("no llegaron datos de vídeo a tiempo"))??;
    Ok((server, n))
}

async fn mpv_checks(r: &mut Report, rt: &tokio::runtime::Handle, exe: &std::path::Path, url: &str) {
    let input_conf = match crate::mpv::write_input_conf() {
        Ok(p) => p,
        Err(e) => {
            r.check::<()>("input.conf", Err(e), |_| String::new());
            return;
        }
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<MpvEvent>();
    let opts = MpvOptions {
        exe: exe.to_path_buf(),
        wid: None,
        volume: 0.0,
        muted: true,
        hwdec: false,
        rewind_minutes: Some(1),
        disk_cache: true,
        input_conf,
        log_file: Some(paths::logs_dir().join("mpv-selftest.log")),
        no_media_controls: false,
    };
    let mpv = match Mpv::spawn(rt, &opts, move |ev| {
        let _ = tx.send(ev);
    }) {
        Ok(m) => m,
        Err(e) => {
            r.check::<()>("mpv (IPC)", Err(e), |_| String::new());
            return;
        }
    };

    let version = mpv.request(json!(["get_property", "mpv-version"])).await;
    if r.check("mpv por IPC (tubería con nombre)", version, |v| {
        v.to_string()
    })
    .is_none()
    {
        return;
    }
    let bindings = mpv.request(json!(["get_property", "input-bindings"])).await;
    r.check(
        "Atajos dentro del vídeo (input.conf)",
        bindings.and_then(|b| {
            let n = b
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|x| {
                            x.get("cmd")
                                .and_then(Value::as_str)
                                .is_some_and(|c| c.contains("purpura"))
                        })
                        .count()
                })
                .unwrap_or(0);
            if n >= 10 {
                Ok(n)
            } else {
                Err(anyhow!("sólo {n} atajos cargados"))
            }
        }),
        |n| format!("{n} atajos activos"),
    );

    mpv.load(url, &[]);
    let started = Instant::now();
    let mut pos = 0.0;
    let mut range = None;
    let mut playing_at = None;
    // Esperamos a acumular ~20 s de caché para probar el retroceso.
    while started.elapsed() < Duration::from_secs(70) {
        match tokio::time::timeout(Duration::from_secs(1), rx.recv()).await {
            Ok(Some(MpvEvent::Prop(name, v))) => match name.as_str() {
                "time-pos" => {
                    if let Some(p) = v.as_f64() {
                        pos = p;
                        if playing_at.is_none() && p > 0.5 {
                            playing_at = Some(started.elapsed());
                        }
                    }
                }
                "demuxer-cache-state" => range = crate::mpv::seekable_range(&v),
                _ => {}
            },
            Ok(Some(MpvEvent::Closed)) | Ok(None) => break,
            _ => {}
        }
        if let Some((s, e)) = range
            && e - s >= 20.0
            && pos > 5.0
        {
            break;
        }
    }
    let Some(first_frame) = playing_at else {
        r.check::<()>(
            "Reproducción del directo",
            Err(anyhow!("mpv no empezó a reproducir")),
            |_| String::new(),
        );
        return;
    };
    r.check("Reproducción del directo", Ok(first_frame), |d| {
        format!("primer fotograma a los {:.1} s", d.as_secs_f32())
    });

    // Retroceso
    let before = mpv
        .request(json!(["get_property", "time-pos"]))
        .await
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(pos);
    let rewind = async {
        mpv.request(json!(["seek", -10, "relative"])).await?;
        tokio::time::sleep(Duration::from_millis(800)).await;
        let after = mpv
            .request(json!(["get_property", "time-pos"]))
            .await?
            .as_f64()
            .context("sin posición")?;
        anyhow::ensure!(
            after < before - 5.0,
            "la posición no retrocedió ({before:.1} → {after:.1})"
        );
        Ok((before, after))
    }
    .await;
    r.check(
        "Retroceder el directo (caché en disco)",
        rewind,
        |(b, a)| {
            format!(
                "{b:.1} s → {a:.1} s; rango disponible {:?}",
                range.map(|(s, e)| (s.round(), e.round()))
            )
        },
    );

    // Clip local
    let clip = async {
        let state = mpv
            .request(json!(["get_property", "demuxer-cache-state"]))
            .await?;
        let (_, end) = crate::mpv::seekable_range(&state).context("caché vacía")?;
        let path = std::env::temp_dir().join("purpura-selftest-clip.ts");
        let _ = std::fs::remove_file(&path);
        mpv.request(json!([
            "dump-cache",
            end - 8.0,
            end,
            path.display().to_string()
        ]))
        .await?;
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&path);
        anyhow::ensure!(size > 20_000, "clip demasiado pequeño ({size} bytes)");
        Ok(size)
    }
    .await;
    r.check("Clip local de los últimos segundos", clip, |n| {
        format!("{} KB", n / 1024)
    });
    drop(mpv);
}

/// Resultado de la prueba de chat: tiempos medidos desde que se pide unirse.
struct ChatProbe {
    room: String,
    joined_ms: u128,
    first_ms: Option<u128>,
    count: usize,
    /// Mediana de (hora de llegada − hora del servidor de Twitch) de cada mensaje.
    median_delay_ms: Option<i64>,
    sample: String,
}

async fn chat_check(rt: &tokio::runtime::Handle, login: &str) -> anyhow::Result<ChatProbe> {
    let (tx, mut rx) = mpsc::unbounded_channel::<ChatEvent>();
    let cmd = chat::spawn(rt, move |ev| {
        let _ = tx.send(ev);
    });
    let start = Instant::now();
    cmd.send(ChatCmd::Join(login.to_string()))?;
    let deadline = start + Duration::from_secs(15);
    let mut room = None;
    let mut joined_ms = 0;
    let mut first_ms = None;
    let mut delays = Vec::new();
    let mut sample = String::new();
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Some(ChatEvent::RoomState { room_id, .. })) if room.is_none() => {
                joined_ms = start.elapsed().as_millis();
                room = Some(room_id);
            }
            Ok(Some(ChatEvent::Line(line))) => {
                first_ms.get_or_insert(start.elapsed().as_millis());
                delays.push((chrono::Local::now() - line.time).num_milliseconds());
                if sample.is_empty() {
                    sample = format!(
                        "{}: {}",
                        line.display,
                        line.text.chars().take(60).collect::<String>()
                    );
                }
            }
            _ => {}
        }
    }
    drop(cmd);
    let room = room.context("no llegó ROOMSTATE (¿conexión al chat bloqueada?)")?;
    delays.sort_unstable();
    Ok(ChatProbe {
        room,
        joined_ms,
        first_ms,
        count: delays.len(),
        median_delay_ms: delays.get(delays.len() / 2).copied(),
        sample: if sample.is_empty() {
            "(chat tranquilo)".into()
        } else {
            sample
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_check_plan_uses_bundled_client_id_when_custom_mode_off() {
        let bundled = Some("abcdefghijklmnopqrstuvwxyz0123");
        let cfg = Config::default();
        assert_eq!(
            plan_api_checks(&cfg, bundled, false),
            ApiCheckPlan {
                device_flow_client_id: Some("abcdefghijklmnopqrstuvwxyz0123".into()),
                run_account_checks: true,
            }
        );
    }

    #[test]
    fn api_check_plan_runs_account_checks_when_session_exists_and_client_id_empty() {
        let cfg = Config::default();
        assert_eq!(
            plan_api_checks(&cfg, None, true),
            ApiCheckPlan {
                device_flow_client_id: None,
                run_account_checks: true,
            }
        );
        assert_eq!(
            plan_api_checks(&cfg, None, false),
            ApiCheckPlan {
                device_flow_client_id: None,
                run_account_checks: false,
            }
        );
    }

    #[test]
    fn api_check_plan_uses_custom_client_id_when_enabled() {
        let bundled = Some("abcdefghijklmnopqrstuvwxyz0123");
        let cfg = Config {
            client_id: "customclientidtest0123456789ab".into(),
            use_custom_client_id: true,
            ..Config::default()
        };
        assert_eq!(
            plan_api_checks(&cfg, bundled, false),
            ApiCheckPlan {
                device_flow_client_id: Some("customclientidtest0123456789ab".into()),
                run_account_checks: true,
            }
        );

        let empty_custom = Config {
            client_id: String::new(),
            use_custom_client_id: true,
            ..Config::default()
        };
        assert_eq!(
            plan_api_checks(&empty_custom, bundled, true),
            ApiCheckPlan {
                device_flow_client_id: None,
                run_account_checks: true,
            }
        );
    }
}
