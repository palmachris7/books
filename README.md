# Books

Lector de EPUB y PDF para terminal con tres modos sincronizados:

- **Texto**: lectura fluida con tipografía estilizada (negrita, cursiva, código, enlaces, citas y tablas);
- **Zen**: lectura rápida RSVP con guía focal ORP y pausa con contexto;
- **Gráfico**: lector Kitty/MuPDF estilo Zathura con scroll continuo, pliego dual, búsqueda visual, TOC, hints y diccionario.

## Arquitectura

```text
src/
├── main.rs            # Entrada CLI y guarda de terminal
├── app.rs             # Bucle de eventos, redibujado por cambios y guardado con debounce
├── config.rs          # Configuración, progreso y escritura atómica
├── theme.rs           # Paleta unificada Nord Dark / Papel claro
├── book/              # Formatos (EPUB, PDF) y parser estructurado (parse/)
├── library/           # Escaneo O(N), portadas perezosas y UI de biblioteca
└── reader/            # Modos texto, zen y gráfico (graphic/)
```

## Instalación

```sh
brew tap palmachris7/tap
brew install palmachris7/tap/books
```

En macOS con Apple Silicon instala el binario precompilado del release.

### Desde fuente (Cargo)

```sh
cargo install --git https://github.com/palmachris7/books
```

## Requisitos

- Rust edition 2024;
- Kitty (u otro terminal compatible con el protocolo gráfico de Kitty) para el modo gráfico;
- fuentes del sistema para el renderizado MuPDF.

## Uso

```sh
books
books /ruta/a/biblioteca
books /ruta/al/libro.pdf
books /ruta/al/libro.epub
books --discover
books --version
```

La configuración (tema, vista, WPM, bloques y carpetas) y el progreso se guardan de forma atómica en:

```text
~/.config/books/config.conf
~/.config/books/progress.conf
```

## Atajos

### Biblioteca

- `hjkl` / flechas: mover selección;
- `Enter` (o doble clic): abrir libro (EPUB en texto, PDF en gráfico);
- `i`: ficha del libro (autor, formato, tamaño, progreso, ruta);
- `v` / `z`: abrir directamente en modo gráfico / Zen;
- `/`: buscar por título, autor o ruta;
- `g`: alternar vista cuadrícula / lista;
- `d`: ver duplicados;
- `c`: elegir carpetas de biblioteca;
- `t`: alternar tema oscuro / claro;
- `?` / `F1`: ayuda;
- `q`: salir.

### Modo texto

- `j/k`, `↑/↓`, rueda: desplazar línea;
- `h/l`, `←/→`, `Space`, `Backspace`, `PgUp/PgDn`: desplazar pantalla;
- `Ctrl-d` / `Ctrl-u`: media pantalla;
- `]` / `[`: siguiente / anterior capítulo;
- `gg` / `G` / `Home` / `End`: inicio / final del capítulo;
- `Tab`: índice de capítulos con filtro;
- `/` / `n` / `N`: buscar en todo el libro con resaltado;
- `+/-`: tamaño de texto OSC 66 (si el terminal lo soporta);
- `t`: tema oscuro / claro;
- `v` / `z`: modo gráfico / Zen;
- `?` / `F1`: ayuda;
- `Esc` / `q`: volver a la biblioteca.

### Modo Zen

- `Space`: pausar / reanudar (muestra contexto al pausar);
- `←/→` (`h/l`): retroceder / avanzar 1 palabra (`↑/↓`: 5 palabras);
- `c`: alternar 1, 2 o 3 palabras por bloque;
- `+/-`: velocidad en palabras por minuto (persistida);
- `t`: tema oscuro / claro;
- `v`: modo gráfico;
- `Esc`: volver al modo texto;
- `q`: volver a la biblioteca.

### Modo gráfico (Zathura / Kitty)

- `j/k`, flechas, rueda: scroll continuo entre páginas;
- `h/l`, `←/→`: desplazar en X (si hay zoom) o cambiar página;
- `J/K`, `PgDn/PgUp`: siguiente / anterior página o pliego;
- `Space`, `Ctrl-d`/`Ctrl-u`, `Ctrl-f`/`Ctrl-b`, `Backspace`: avance / retroceso de pantalla;
- `gg`, `G`, `<N>G`: inicio, final o página `N`;
- `s` / `a` / `=` / `0`: ajustar ancho / página / restablecer;
- `+/-`: zoom (PDF) o tamaño de fuente (EPUB);
- `d` / `D`: 1/2 páginas y portada sola;
- `r` / `R`: rotar +90° / -90°;
- `t` / `I`: tema oscuro/claro e inversión de imágenes;
- `Tab`: índice interactivo con filtro;
- `f` / `Ctrl+Click`: hints de enlaces;
- `/` / `?` / `n` / `N`: búsqueda visual con resaltado;
- `Ctrl-o` / `Ctrl-i`: historial de saltos;
- `m<x>` / `'<x>`: guardar e ir a marcas;
- `:`: comandos (`:42`, `:toc`, `:dual`, `:cover`, `:fit`, `:width`, `:zoom 150`, `:rotate 90`, `:invert`, `:help`, `:q`);
- `w/b` o arrastre con ratón (doble clic selecciona palabra): selección instantánea;
- `y` / `Enter`: copiar al portapapeles (`pbcopy` + OSC 52) / diccionario;
- `F1` / `g?`: ayuda;
- `z` / `Esc` / `q`: Zen / texto / biblioteca.

## Licencia

MuPDF y el parser documental derivado de Bookokrat están bajo licencia AGPL-3.0-or-later. Revisa sus obligaciones antes de distribuir binarios compilados.
