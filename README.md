# Purpura

Cliente de escritorio **ligero y no oficial** para ver directos de Twitch en Windows.
El vídeo lo reproduce [mpv](https://mpv.io) con decodificación por GPU, incrustado en una
interfaz nativa escrita en Rust ([egui](https://github.com/emilk/egui)). Los streams los
resuelve [Streamlink](https://streamlink.github.io) y los datos de la cuenta vienen de la
**API oficial Helix** de Twitch.

> Purpura no está afiliado a Twitch. Para seguir canales, suscribirte o donar bits usa el
> botón «Abrir en Twitch» (esas acciones no están disponibles en la API).

## Consumo medido (Windows 11, RTX 5060, directo 1080p60 + chat activo)

| | CPU (% de un núcleo) | Memoria privada |
|---|---|---|
| Purpura en reposo (Inicio, sin directo) | 0,05 % (29 ms en 60 s) | ~86 MB |
| Purpura (interfaz + mpv + Streamlink) | 12–14 % (la interfaz, 2,9–4,9 % según el chat y sus emotes animados) | ~423–426 MB |
| Purpura minimizado (sólo audio) | ~5 % | ~390 MB |
| 3 directos en mosaico (modo ligero) | ~30 % | ~780–860 MB |
| 6 directos en mosaico (1 a 1080p60 y 5 a 480p) | ~40 % (2,5 % de 16 núcleos) | ~1,3–1,4 GB |
| Microsoft Edge con twitch.tv (referencia aproximada) | — | ~1,9 GB |

Las fuentes (Segoe UI, emoji y CJK para títulos en japonés, chino o coreano) se proyectan
en memoria desde `C:\Windows\Fonts` en vez de copiarse: no suman memoria privada, aunque
el «conjunto de trabajo» de la interfaz muestre ~50 MB más de páginas compartidas.

## Descargar y usar

1. Descarga **`Purpura-<versión>-windows-x64.exe`** de la
   [última versión](https://github.com/Rumplestinki/purpura/releases/latest). Es un solo
   archivo: no hay nada que descomprimir.
2. Ábrelo. Como el programa no está firmado, Windows puede avisar:
   - SmartScreen («Windows protegió su PC»): pulsa **«Más información» → «Ejecutar de todas
     formas»**.
   - Si el navegador lo marca como poco habitual, elige **«Conservar»** en la lista de
     descargas.

   Puedes comprobar el archivo con `SHA256SUMS.txt`, publicado junto al exe:
   `Get-FileHash .\Purpura-<versión>-windows-x64.exe` debe dar el mismo hash.
3. Purpura pregunta si quieres **instalarla en este equipo** (se copia a
   `%LOCALAPPDATA%\Programs\Purpura` sin permisos de administrador, aparece en el menú Inicio
   y, si quieres, en el escritorio) o **usarla sin instalar** desde el propio archivo. Sólo la
   copia instalada se actualiza sola.
4. Si faltan Streamlink o mpv, una tarjeta ofrece instalarlos con winget, indicar su ruta o
   abrir su página de descarga. Streamlink se instala para tu usuario; mpv sólo tiene
   instalador para todo el equipo, así que Windows pedirá permiso.
5. Para actualizar, usa **Ajustes → Acerca de Purpura** (tus ajustes y tu sesión se conservan).
   Para desinstalar, **Ajustes → Instalación → Desinstalar Purpura…**; los clips de
   `Vídeos\Purpura` no se borran.

## Actualizaciones

Purpura comprueba en segundo plano una vez cada 24 horas (10 segundos después de arrancar) si
hay una versión nueva publicada en GitHub Releases
(`api.github.com/repos/Rumplestinki/purpura/releases/latest`).

- **Qué se envía:** únicamente las cabeceras `User-Agent: Purpura/<versión>` y
  `Accept: application/vnd.github+json`. No se envía ningún dato personal, configuración ni
  token de tu sesión de Twitch.
- **Cómo funciona:** si Purpura está instalada en `%LOCALAPPDATA%\Programs\Purpura`, puedes
  descargar e instalar la actualización desde **Ajustes → Acerca de Purpura** (se verifican el
  tamaño y el hash SHA-256 de `SHA256SUMS.txt` antes de sustituir `Purpura.exe`); en otro caso
  se abre la página de la release en el navegador.
- **Cómo desactivarlo:** desmarca **«Buscar actualizaciones al iniciar»** en
  **Ajustes → Acerca de Purpura**.

## Requisitos

```powershell
winget install Streamlink.Streamlink
winget install shinchiro.mpv
```

Para compilar: Rust estable (edición 2024) con el toolchain MSVC.

## Instalar desde el código

Al compilar tú mismo, `target\release\purpura.exe` no ofrece instalarse (es una compilación
de desarrollo); usa el script:

```powershell
powershell -ExecutionPolicy Bypass -File .\instalar.ps1            # menú Inicio
powershell -ExecutionPolicy Bypass -File .\instalar.ps1 -Escritorio # + acceso en el escritorio
powershell -ExecutionPolicy Bypass -File .\instalar.ps1 -Desinstalar
```

## Iniciar sesión (opcional)

Sin sesión puedes ver cualquier canal por nombre y leer el chat. Para ver tus seguidos,
escribir en el chat, explorar, ver vídeos/clips, moderar y recibir avisos:

1. Abre **Ajustes → Cuenta de Twitch** y pulsa **«Iniciar sesión con Twitch»**.
2. Se abre `twitch.tv/activate` con el código: autoriza en la web de Twitch y listo
   (entras con tu usuario y contraseña en Twitch; Purpura nunca los ve).

Purpura habla directamente con Twitch, sin servidor intermedio, y los tokens se guardan
cifrados con DPAPI de Windows (`%APPDATA%\Purpura\session.bin`).

Si ya tenías sesión de una versión anterior, cierra sesión y vuelve a entrar una vez para
conceder los permisos nuevos de moderación (modos del chat, advertencias, escudo y ver desde
cuándo te sigue alguien). Todo lo demás sigue funcionando sin hacerlo.

**Opción avanzada (Client ID propio):** si prefieres usar tu propia aplicación o compilaste
desde el código sin Client ID incluido, despliega **Opciones avanzadas → Usar mi propio Client ID**
en **Ajustes → Cuenta de Twitch** (o pega tu *Client ID* si no hay uno incluido):

1. Entra en <https://dev.twitch.tv/console> → **Register Your Application**.
2. Nombre: el que quieras · OAuth Redirect URL: `http://localhost` ·
   Categoría: *Application Integration* · **Client Type: Public**.
3. Pega el *Client ID* en Purpura y pulsa **«Iniciar sesión con Twitch»**.

## Funciones

**Lo de siempre:** directos, chat (leer y escribir, respuestas, `/me`), emotes de Twitch,
7TV, BTTV y FFZ (animados), insignias, canales seguidos en vivo, explorar categorías y
directos populares, búsqueda, página de canal con vídeos (VOD) y clips, calidad, volumen
por canal.

**Escritorio:**

- **Bandeja del sistema:** al cerrar la ventana Purpura sigue en la bandeja para avisarte de
  los directos. Lo que estabas viendo se pausa (los directos se detienen), salvo si lo habías
  puesto en **sólo audio**: eso sigue sonando. Al volver a abrirla, los directos vuelven en
  vivo y los vídeos siguen donde estaban.
  Para salir del todo: clic derecho en el icono → Salir.
  Se puede desactivar en Ajustes → Escritorio.
- **Notificaciones de Windows** a nombre de Purpura, con el avatar del canal; al pulsarla se
  abre el directo. Una sola ventana: abrir Purpura otra vez muestra la que ya está abierta.
- **Teclas multimedia** y panel de medios de Windows (reproducir/pausa, título y canal).
- **Ahorro de energía:** con la ventana minimizada apaga el vídeo y deja el audio. Opcional
  (desactivado de serie, en Ajustes → Reproducción): con batería limitar la calidad a 720p60 y
  restaurarla al enchufar (si eliges la calidad a mano, se respeta).
- **Recordatorios:** en «Acerca de» → próximos directos, «🔔 Avisarme» te avisa cuando empiece.

**Apariencia:** color de acento (violeta, azul, turquesa, verde, naranja, rosa) y modo OLED
(negro puro) en Ajustes → Apariencia; el borde y la barra de título de la ventana usan el
mismo color. Mientras ves un directo la barra lateral queda en avatares para dar más sitio
al vídeo, y el vídeo se ajusta a su proporción sin bandas negras arriba y abajo.

**Vídeos grabados:** velocidad 1× → 1,25× → 1,5× → 1,75× → 2× (clic derecho vuelve a 1×),
sin columna de chat vacía, y fila **«Continuar viendo»** en Inicio y Siguiendo con lo que te
quedó a medias (clic derecho para quitarlo).

**Chat:**

- Los modos activos (lento, seguidores, únicos…) y «🛡 Mod» salen en la ayuda de la caja de
  escribir, con su explicación al pasar el ratón.
- Al estrechar la ventana, el chat **baja debajo del vídeo** en cuanto así el vídeo se ve
  más grande, y vuelve al lateral al ensancharla.
- Densidad compacta, normal o cómoda; **ignorar usuarios** (desde su ficha o clic derecho);
  filtro **sólo menciones** (`@`).
- **Chat en ventana aparte** (⧉): el vídeo ocupa todo el ancho de la principal.
- **Chat del mosaico combinado** (⊞): los chats de todos los directos del mosaico en una lista,
  con una etiqueta del canal en cada mensaje.

**Moderación** (en tu canal y donde seas moderador), con la API oficial de Twitch:

- **Ficha de usuario** (pulsa su nombre en el chat, o búscalo en el menú 🛡 → «Ficha de un
  usuario»), como en la web: avatar, insignias, fecha de la cuenta, desde cuándo sigue el
  canal, si está baneado o expulsado (en tu canal), sus últimos mensajes y, si moderas,
  las acciones: expulsar 1 min / 10 min / 1 h / 1 día, **advertir**, **banear**, quitar el
  ban e historial en Twitch.
- Clic derecho en un mensaje: borrarlo, expulsar, advertir o banear. Banear, advertir,
  limpiar el chat y el modo escudo **piden confirmación** y permiten escribir un motivo.
- Menú 🛡 del chat: buscar la ficha de un usuario, modo lento, sólo seguidores (con
  antigüedad), sólo suscriptores, sólo emotes, mensajes únicos, modo escudo y limpiar el chat.
- Comandos escritos (se ejecutan directamente): `/ban usuario [motivo]`,
  `/timeout usuario [30s|10m|2h|1d|1w] [motivo]`, `/unban`, `/warn usuario motivo`, `/clear`,
  `/slow [segundos]`, `/slowoff`, `/followers [duración]`, `/followersoff`, `/subscribers`,
  `/subscribersoff`, `/emoteonly`, `/emoteonlyoff`, `/uniquechat`, `/uniquechatoff`,
  `/shield`, `/shieldoff`, `/me` y `/ayuda`.

**Lo nuevo:**

- **Inicio y Siguiendo:** pulsa `◆ Purpura` para abrir **Inicio** con directos destacados,
  recomendaciones según tus categorías seguidas, «Continuar viendo» y categorías populares.
  **Siguiendo** añade a tus canales en directo y «Continuar viendo» tres secciones nuevas:
  **vídeos recientes**, **canales en directo que podrían gustarte** (o populares en tu idioma)
  y **próximos directos** de los próximos 7 días.
- **Buscador de arriba:** sugiere canales al escribir (los que están en directo primero) y
  acepta nombres o enlaces de twitch.tv. Clic en uno para verlo (o su página, si está
  desconectado); **clic derecho** o «⊞» para añadirlo al mosaico sin quitar el que ves. Intro
  sin elegir ninguno, o la lupa, abre la búsqueda completa, donde el clic derecho también añade.
- **Controles sobre el vídeo:** la barra del reproductor se superpone sobre la parte inferior
  del vídeo al mover el ratón y se oculta sola tras unos segundos sin actividad (se mantiene
  visible al pausar, arrastrar o abrir un menú). Si la ventana es estrecha y no caben todos
  los botones, los demás pasan al menú **«⋯»** con su atajo.
- **Retroceder el directo** (opcional, apagado de serie: se activa en Ajustes) hasta 30 min, con
  caché en disco, no en RAM, y volver al directo con `L`. Apagado no graba nada y, al reanudar
  una pausa, vuelves al directo como en Twitch.
- **Clips locales al instante** con `C` (en directo, con el retroceso activado): guarda los
  últimos N segundos en `Videos\Purpura`.
- **Momentos destacados:** detecta picos del chat (risas, jugadas) y, con el retroceso activado,
  te deja volver a ese instante del vídeo o guardarlo como clip.
- **Mosaico** de hasta 6 directos; el enfocado tiene el audio, el chat y tu calidad
  preferida (al cambiar de directo, el nuevo sube y el anterior baja a la de los demás). Modo ligero
  para los secundarios (sin un proceso de Streamlink cada uno). Se reparten en filas según
  la forma de la ventana (2 lado a lado, 3 = uno arriba y dos abajo, 5 = dos y tres,
  6 = tres y tres) sin dejar huecos. Cada directo lleva una cabecera con su avatar,
  categoría, espectadores y calidad, y estos controles:
  - 🔇/🔊 para **escuchar varios a la vez** (el principal sigue con su chat y controles;
    la rueda sobre un directo que suena cambia su volumen).
  - La **calidad** de un directo pequeño («480p ▾») abre un menú: «Ver este en calidad
    alta» lo hace principal (primer puesto, tu calidad preferida y retroceso) y el
    anterior baja a la de los demás (cada uno se recarga un par de segundos).
  - **Poner en principal** (icono de un recuadro grande con tres pequeños): ese directo
    pasa arriba, más grande y con tu calidad preferida, y los demás quedan en una fila
    debajo. El mismo icono en el principal vuelve a la cuadrícula (todos del mismo tamaño).
    También con **clic derecho** sobre el vídeo. Se recuerda el modo elegido. Si das el
    sonido a uno de abajo, el grande sigue en tu calidad (se ve casi a pantalla completa).
  - **Doble clic** sobre un directo: verlo solo en grande; otro doble clic vuelve al mosaico.
  - ▢ **ver sólo ese, en grande**; «⊞ Volver al mosaico» o `Esc` para volver. Mientras,
    los demás siguen sin imagen (no gastan en decodificar).
  - La calidad de **los demás** se elige en Ajustes → Reproducción o en la fila de calidad
    del reproductor (⚙ → «Los demás»).
- **Ventana flotante** siempre visible (`P`) y **pantalla completa** (`F`).
- **Modo escucha** (`A`): pasa el directo a sólo audio y deja el chat a pantalla completa.
  Medido: de ~9 Mbit/s a ~0,3 Mbit/s y la mitad de CPU.
- **Modo cine** (`T`): oculta barras e información y deja sólo el vídeo, los controles y el
  chat; `H` oculta o muestra el chat.
- **Historial del chat:** al abrirlo carga los mensajes recientes (recent-messages.robotty.de,
  el servicio de Chatterino y DankChat; se puede desactivar en Ajustes → Chat). El chat
  llega en tiempo real: lo que va unos segundos por detrás es el vídeo, como en la web.
- **Acerca de** (botón ℹ bajo el vídeo o tecla `I`, y en la página del canal): biografía,
  seguidores, Partner/Afiliado, fecha de alta, idioma, equipo, etiquetas, avisos de
  contenido, próximos directos y los enlaces que haya en la biografía. Todo sale de la API
  oficial; los paneles con imágenes sólo están en la web de Twitch (botón «Paneles en Twitch»).
- **Selector de emotes** (botón ☺ junto al cuadro de texto): pestañas con tus emotes de
  Twitch (suscripciones, Prime, globales), los del canal (7TV, BTTV, FFZ), los globales y
  los recientes, con buscador. Al pulsar uno se añade al mensaje; no se envía nada hasta
  que pulsas Intro. Sólo se descargan y animan los emotes que se ven.
- **Menús sobre el vídeo:** los menús, avisos y descripciones que caen encima del vídeo
  (p. ej. las sugerencias del buscador o el menú de calidad) se ven: la ventana del vídeo se
  recorta debajo.
- **Interfaz adaptable:** la barra lateral se reduce a avatares (botón `«`, arrastrando su
  borde o en ventanas estrechas) y el chat se coloca al lado o debajo según dónde el vídeo
  quede más grande.
- **Mini reproductor flotante** al navegar: se mueve arrastrando la cabecera y cambia de
  tamaño desde la esquina; recuerda posición y tamaño.
- **Avisos inteligentes:** avisan sólo al empezar un directo nuevo (una vez por directo),
  con reglas opcionales por canal, juego o palabras en el título.
- Chat con filtros: ocultar bots, palabras resaltadas u ocultas, ficha de usuario con su
  historial, autocompletado de emotes y nombres con `Tab`, pausa al desplazarse.

## Atajos

| Tecla | Acción |
|---|---|
| Espacio / clic en el vídeo | Pausa o reanuda (en el mosaico, el primer clic elige el directo) |
| Clic derecho en el vídeo | Pausa o reanuda (en el mosaico: ponerlo en principal, arriba y más grande) |
| M | Silenciar |
| F / doble clic en el vídeo | Pantalla completa (en el mosaico, el doble clic lo ve solo en grande o vuelve al mosaico) |
| P | Ventana flotante |
| ← / → | −10 s / +10 s |
| ↑ / ↓ / rueda sobre el vídeo | Volumen |
| L | Ir al directo |
| C | Guardar clip local |
| T | Modo cine |
| H | Ocultar o mostrar el chat |
| A | Modo escucha (sólo audio) |
| I | Mostrar u ocultar «Acerca de» bajo el vídeo |
| Esc | Salir de pantalla completa, flotante, de ver uno solo del mosaico o del modo cine |
| Retroceso o botón atrás del ratón | Página anterior |

## Línea de comandos

```text
purpura --channel ibai              abre un canal al arrancar
purpura --channel ibai,xqc,auronplay  el primero en grande y el resto en mosaico
purpura --selftest [canal]          diagnóstico completo (Streamlink, mpv, retroceso, clips, chat, emotes y,
                                    con sesión, seguidos, explorar, búsqueda, VOD, clips y chat con tu cuenta;
                                    no escribe nada en Twitch)
```

Variable `PURPURA_MPV_LOG=1`: guarda el registro detallado de mpv en `%LOCALAPPDATA%\Purpura\logs`.

## Dónde guarda las cosas

- Configuración y sesión: `%APPDATA%\Purpura`
- Caché de imágenes, caché de vídeo y registros: `%LOCALAPPDATA%\Purpura`
- Clips: `%USERPROFILE%\Videos\Purpura` (configurable)

## Desarrollo

```powershell
cargo test                       # pruebas unitarias
cargo clippy --all-targets -- -D warnings
cargo run -- --selftest          # prueba de punta a punta contra Twitch
```

Estructura:

```text
src/
  main.rs        arranque, CLI, icono
  app/           interfaz (estado, reproductor, chat, navegación, ajustes)
  mpv.rs         mpv incrustado (--wid) y su IPC JSON por tubería con nombre
  streamlink.rs  calidades, servidor local de baja latencia y URLs de VOD/clips
  helix.rs       API oficial de Twitch
  auth.rs        Device Code Flow + renovación de tokens
  chat.rs        IRC (twitch-irc) y tokenizador de emotes/enlaces/menciones
  emotes.rs      7TV, BTTV y FFZ
  images.rs      caché de imágenes con GIF/WebP animados
  moments.rs     detector de picos del chat
  alerts.rs      reglas de avisos
  win.rs         ventanas hijas, foco y job object (mpv/streamlink se cierran con la app)
  secure.rs      cifrado DPAPI
```
