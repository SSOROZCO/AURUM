# AURUM — fork visual de slix-player

AURUM es una nueva cara para [cetra3/slix-player](https://github.com/cetra3/slix-player)
(v0.3.0, commit base `6d8052e`). Mismo motor, misma app, interfaz nueva:
dorado apagado sobre negro, cover grande con reflejo, cola lateral y barra de
reproducción flotante.

**Licencia: AGPL-3.0**, igual que el proyecto original. Se mantiene `LICENSE.md`
y los créditos a cetra3. Este fork modifica el código fuente original y lo
distribuye bajo la misma licencia; si lo ofrecés por red, el AGPL exige ofrecer
también el código fuente.

## Qué cambió (solo UI + binding mínimo)

| Archivo | Cambio |
|---|---|
| `ui/theme.slint` | **Nuevo.** Tokens de color, medidas y radios (AURUM_SPEC §2.2) |
| `ui/app.slint` | Reescrito: ventana, fondo, 3 zonas, atajos (idénticos al original) |
| `ui/top_bar.slint` | **Nuevo.** Marca AURUM, pestaña Library, buscador pill, minimizar/maximizar/cerrar |
| `ui/now_playing.slint` | **Nuevo.** Cover grande con reflejo, artista, título, badges, waveform, estado vacío |
| `ui/player_bar.slint` | **Nuevo.** Pill flotante: shuffle, prev, play/pause, next, volumen, menú ⋯, tiempo y seek |
| `ui/track_list.slint` | Reescrito como panel **Queue** (misma lista, mismos callbacks y orden) |
| `ui/controls.slint` | Restilizado + `Badge` y `EqBars` (barras decorativas) |
| `ui/waveform.slint` | Solo colores (dorado) |
| `ui/globals.slint` | +4 propiedades de solo lectura: `format-text`, `sample-rate-text`, `channels-text`, `summary-text` |
| `ui/assets/bg-mountains.jpg` | Fondo generado proceduralmente (montañas + eclipse), libre de derechos |
| `ui/icons/` | +`minus`, `square`, `ellipsis` |
| `src/utils.rs` | +`tech_labels()` y `queue_summary()` (formatean datos que ya existían) |
| `src/app.rs` | Al cargar un track, rellena las 3 propiedades de badges; las limpia al cambiar de carpeta |
| `src/track_list.rs` | `resync()` actualiza el resumen "N tracks · H:MM:SS" |

## Qué NO cambió

`audio.rs`, `scan.rs`, `db.rs`, `mpris.rs`, `waveform.rs`, `state.rs` y `main.rs`
están intactos. `Cargo.toml` y `Cargo.lock` no se tocaron: `rodio 0.22.2`,
`symphonia 0.5`, `fjall 3.1.4` y `souvlaki 0.8` siguen exactamente igual. Playback,
scan, caché, resume, media keys y el formato de la base de datos son los del
original (una base creada por slix-player se abre sin migración).

## Cómo compilar

Requiere **Rust ≥ 1.92** (Slint 1.18 lo exige) y, en Linux, las librerías de
desarrollo de ALSA, fontconfig, xkbcommon, wayland, x11 y dbus.

```bash
# Debian/Ubuntu
sudo apt install libasound2-dev libfontconfig1-dev libxkbcommon-dev \
                 libwayland-dev libx11-dev libdbus-1-dev pkg-config build-essential
cargo build --release
./target/release/slix-player
```

El binario y la carpeta de datos siguen llamándose `slix-player` a propósito,
para no romper el estado guardado ni el `.desktop` del original.

## Atajos (idénticos al original)

`Space` play/pausa · `←/→` ±5 s · `Shift+←/→` ±30 s · `0–9` salta a 0–90 % ·
`Home` reinicia · `Ctrl+←/→` anterior/siguiente · `↑/↓` volumen · `M` mute ·
`S` shuffle · `L` ir al track actual · `Ctrl+F` o `/` buscar · `Enter` en la
búsqueda = reproduce el primer resultado · `Esc` limpia la búsqueda ·
`Ctrl+O` abrir carpeta · `Ctrl+Q` salir. En macOS, `Cmd` en lugar de `Ctrl`.

## Decisiones de diseño (la imagen de referencia es solo estética)

Regla aplicada: si el motor no da un dato, **no se muestra** (sin UI falsa).

| Elemento de la referencia | Estado en AURUM | Motivo |
|---|---|---|
| Badges `FLAC` / `48 kHz` / `Stereo` | **Reales**: formato por extensión; kHz y canales de symphonia (ya cacheados) | — |
| Bit depth (`24 bit`) | Oculto — `TODO-backend` | `read_metadata` no lo lee |
| Álbum, género, año, quote | Oculto — `TODO-backend` | el scan solo lee artista y título |
| `BIT-PERFECT` | Oculto | el backend no puede garantizarlo |
| Chip `DAC (USB) …` | Oculto — `TODO-backend` | solo se usa `open_default_sink()`, sin nombre ni rate |
| Repeat / badge `1` | No existe | el original no tiene modo repeat |
| Pestaña Playlists | No existe | el original no tiene playlists |
| Mini-cover en cada fila de la cola | No existe | solo se conoce el cover del track actual |
| Engranaje | No existe | no hay pantalla de ajustes |
| Visualizador inferior | Barras decorativas, se mueven solo al sonar | no hay FFT; la waveform real se conserva |
| Menú ⋯ | Solo "Open folder" | no se agregan funciones nuevas |

Para cerrar los `TODO-backend` hay que ampliar `read_metadata` y el esquema de
`fjall` (invalida la caché existente); es una decisión aparte.

## Limitaciones conocidas

- Navegación por teclado: los atajos globales funcionan, pero los botones no
  reciben foco con `Tab` ni muestran anillo de foco (solo el buscador lo tiene).
  Los botones sí tienen hover y pressed.
- La cola se contrae de 340 px a 280 px cuando la ventana es angosta; la ventana
  tiene un mínimo de 900×560.
- La fuente es Geist (la del original), no una serif; no se cambió la jerarquía.
- La cola muestra el total de las pistas visibles; durante un scan se actualiza
  al terminar (mientras tanto se ve el progreso "Analysing… n/m").
- Menú ⋯ y arrastre de ventana dependen del backend winit; no se probaron en
  macOS ni Windows.

## Repeat (Off → All → One)

Botón nuevo en la PlayerBar, justo a la derecha de «siguiente», con el mismo
tamaño y estilo que Shuffle. Ciclo: **Off → Repeat All → Repeat One → Off**.
Se cambia con el botón o con la tecla `R`.

| Estado | Icono | Comportamiento al terminar un tema solo |
|---|---|---|
| Off | gris apagado, sin badge | igual que antes: avanza y para al final de la cola |
| Repeat All | dorado (`Theme.gold`) | tras el último tema vuelve al primero |
| Repeat One | dorado + badge «1» | vuelve a reproducir el **mismo** `TrackEntry` desde 0 (no se duplica nada en la cola) |

Next / Prev manuales: en Repeat One pasan al tema siguiente / anterior (no se
quedan trabados). En Repeat All, Next en el último tema salta al primero y Prev
en el primero salta al último. En Off no cambian.

Rendimiento: **no se usa `animation-tick()`** en nada de esto. El «pop» del «1»
(escala 0.6 → 1.0, 180 ms, `ease-out-back`) es un `animate` de propiedad que
corre una sola vez al entrar en Repeat One; el brillo dorado se apaga solo con un
`Timer` de un único disparo (650 ms) que solo está activo justo después de
activar Repeat One. En reposo, en cualquier modo, no hay animación, ni timer, ni
repintado. Accesibilidad: `accessible-label` («Repeat: Off / All / One») y
tooltip al pasar el mouse.

El modo se guarda en la base bajo una clave propia (`repeat`, 1 byte) y se
restaura al abrir. No se cambió el layout de `PlayerState`, así que el estado
guardado por versiones anteriores sigue siendo válido.

### Archivos tocados por Repeat

| Archivo | Cambio |
|---|---|
| `ui/repeat_button.slint` | **Nuevo.** Botón con 3 estados, badge, glow y tooltip |
| `ui/icons/repeat.svg` | **Nuevo.** Dos flechas en bucle (vector, sin imágenes nuevas) |
| `ui/player_bar.slint` | Añade el botón; el bloque de transporte pasa de 184 a 228 px |
| `ui/globals.slint` | `PlayState.repeat-mode` (solo lectura para la UI) y `repeat-cycled()` |
| `ui/app.slint` | Atajo `R` |
| `src/state.rs` | `enum RepeatMode` (Off / All / One) |
| `src/db.rs` | `get_repeat_mode()` / `put_repeat_mode()` (clave `repeat`) |
| `src/app.rs` | Estado `repeat`, `register_repeat()`, `poll_auto_advance` y Next/Prev |

No se tocó `rodio`, `cpal`, `symphonia`, `fjall`, `souvlaki`, el fondo, `EqBars`
ni `poll_playback_progress`.

### Cómo probar Repeat

1. **Off:** con el botón gris, reproducí el penúltimo tema. Al terminar el último
   la reproducción se detiene.
2. **All:** pulsá `R` una vez (icono dorado, sin «1»). Dejá terminar el último
   tema: arranca el primero de la cola.
3. **One:** pulsá `R` otra vez (aparece el «1» con un pop). Dejá terminar un
   tema: se repite el mismo, una y otra vez, y el «1» queda fijo. `Ctrl+→` pasa
   al siguiente tema, que también se repite.
4. Un tercer `R` vuelve a Off. Cerrá y reabrí: el modo se conserva.

Limitación: el loop no es gapless. Al terminar el archivo se vuelve a abrir y
decodificar, por lo que puede haber un corte breve en el punto de repetición
(como mucho un ciclo de polling, 50 ms, más el tiempo de apertura).
