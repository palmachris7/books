# Books — Alcance y roadmap

## Qué es Books

Books es un lector de documentos para terminal, inspirado en Bookokrat.

Objetivo principal: leer varios formatos desde una interfaz rápida, clara y consistente, con posición compartida entre modos de lectura.

## Modos de lectura

Books tendrá tres modos:

1. **Texto**
   - Lectura reflowable.
   - Scroll.
   - Búsqueda.
   - Selección futura.
   - Layout adaptado al ancho del terminal.

2. **Zen**
   - Lectura RSVP palabra por palabra.
   - Conserva la posición canónica del libro.
   - `Space` pausa y reanuda.

3. **Gráfico**
   - Renderizado visual de páginas.
   - Kitty/MuPDF cuando el formato lo permita.
   - Zoom y navegación de páginas.

Los tres modos deben compartir la posición de lectura cuando sea posible.

## Formatos objetivo

### Fase principal

- **EPUB**
- **PDF**

### Fase posterior

- **DJVU**
- **DOCX**

### Posibles formatos futuros

- HTML independiente.
- Markdown independiente.
- Otros formatos abiertos si existe un parser estable y la integración no complica el núcleo.

DOCX no forma parte del alcance inmediato, pero debe mantenerse como objetivo de diseño.

## Arquitectura deseada

```text
                 ┌── modo texto
Formato ─────────┼── modo Zen
                 └── modo gráfico
```

Los formatos no tienen que usar el mismo backend interno:

```text
EPUB → XHTML/HTML → documento estructurado → layout de texto
PDF  → MuPDF → páginas y extracción textual
DJVU → renderer DJVU → páginas y extracción textual
DOCX → XML DOCX → documento estructurado
```

El núcleo común debe encargarse de:

- documento abierto;
- metadatos;
- capítulos, secciones o páginas;
- búsqueda;
- navegación;
- progreso;
- posición guardada;
- selección futura;
- conexión con los tres modos.

Cada formato puede tener un adaptador específico.

## Arquitectura por modo

La arquitectura deseada es directa:

```text
Modo texto   → motor documental completo de Bookokrat
Modo Zen     → motor Zen propio de Books
Modo gráfico → renderer propio de Books, inspirado también en Zathura
```

No se busca usar el motor de Bookokrat en los tres modos.

### Modo texto

El modo texto debe usar el **motor documental completo de Bookokrat** para los formatos incluidos en esta fase:

- detección y carga;
- procesamiento EPUB;
- procesamiento PDF cuando exista flujo textual;
- extracción de texto;
- estructura interna;
- layout y reflow;
- viewport y scroll;
- búsqueda;
- selección;
- enlaces;
- imágenes cuando correspondan;
- navegación interna;
- posiciones y anclas.

Bookokrat aporta el motor de lectura. Books conserva la pantalla, la UX y los controles propios del modo texto.

### Modo Zen

Zen permanece propio de Books.

Usa el texto extraído disponible, pero mantiene:

- su tokenizer;
- su temporización;
- su pausa;
- sus controles;
- su presentación RSVP;
- su lógica específica de posición.

No se porta el modo Zen de Bookokrat.

### Modo gráfico

El modo gráfico permanece propio de Books.

Su diseño puede inspirarse en:

- Zathura;
- MuPDF;
- Bookokrat;
- navegación de páginas;
- zoom;
- búsqueda visual;
- overlays;
- selección gráfica.

No se porta la interfaz gráfica completa de Bookokrat.

## Qué no se copia de Bookokrat

No se copia la aplicación completa:

- keybindings;
- modos Vim completos;
- configuración de teclas;
- biblioteca;
- menús y diálogos;
- jump list;
- SyncTeX;
- estadísticas específicas;
- persistencia propia;
- workflows de Bookokrat;
- integración de terminal propia cuando Books ya tenga una equivalente.

Books conserva:

- sus tres modos;
- sus controles actuales;
- su paleta y diseño;
- su biblioteca;
- su persistencia;
- sus decisiones de UX;
- su posición compartida cuando sea posible.

Antes de portar el motor hay que revisar:

- licencia AGPL;
- dependencias;
- límites del motor documental;
- componentes exclusivos de la aplicación Bookokrat;
- integración con el modo texto de Books.

La prioridad es sustituir el lector simplificado actual únicamente en el modo texto.

## Posición canónica

La posición actual para EPUB es:

```rust
ReaderPosition {
    chapter,
    word,
}
```

Para otros formatos deberá generalizarse sin romper la compatibilidad:

```text
EPUB → capítulo + palabra
PDF  → página + posición textual o palabra
DJVU → página + posición textual o palabra
DOCX → sección + palabra
```

El modelo final debe permitir cambiar entre texto, Zen y gráfico sin perder la posición más precisa disponible.

## Controles que deben conservarse

- `z`: Zen.
- `v`: modo gráfico.
- `Space`: pausar Zen.
- `+/-`: acción contextual existente.
- `Esc`: volver o salir del modo actual.

Los nuevos controles no deben romper los existentes.

## Plan de implementación

### Fase 0 — Base actual

- EPUB funcional.
- Modo texto funcional.
- Modo Zen funcional.
- Modo gráfico funcional.
- Posición compartida aproximada.
- Tests automatizados.

### Fase 1 — Motor Bookokrat en modo texto

- Identificar el límite entre motor y aplicación en Bookokrat.
- Portar el motor documental completo para EPUB y PDF textual.
- Integrarlo únicamente en el modo texto.
- Mantener los keybindings y modos propios de Books.
- Sustituir gradualmente el lector textual simplificado.

### Fase 2 — Zen propio

- Mantener el motor Zen actual.
- Consumir el texto disponible del modo texto cuando sea compatible.
- Conservar su tokenizer, temporización y controles.

### Fase 3 — Gráfico propio

- Mantener MuPDF/Kitty en Books.
- Inspirar navegación y UX gráfica en Zathura.
- Mantener zoom, overlays y controles propios.

### Fase 4 — Validación común

- Validar EPUB en los tres modos.
- Validar PDF en modo texto cuando haya extracción suficiente.
- Validar PDF en modo gráfico.
- Restaurar posiciones inválidas con clamping.
- Validar búsqueda, resize, selección y navegación.

### Fase 5 — DJVU

- Detectar PDF en biblioteca.
- Abrir PDF con el backend gráfico.
- Extraer texto cuando sea posible.
- Permitir modo texto para PDF si la extracción tiene calidad suficiente.
- Permitir Zen sobre texto extraído si la posición puede mapearse de forma estable.
- Mantener MuPDF aislado del backend EPUB.


- Añadir detección y apertura.
- Integrar renderer.
- Evaluar extracción de texto.
- Añadir modo texto/Zen solo si la extracción es usable.

### Fase 5 — DOCX

- Añadir parser DOCX.
- Convertir párrafos, títulos, listas, enlaces e imágenes a un documento común.
- Implementar modo texto primero.
- Añadir Zen sobre el texto normalizado.
- Evaluar renderizado gráfico después.

## Prioridades

1. No romper EPUB.
2. Mantener intactos Zen y gráfico mientras se estabiliza cada backend.
3. Crear un modelo de texto común.
4. Integrar PDF.
5. Añadir DJVU.
6. Añadir DOCX.
7. Considerar HTML y Markdown independientes.

## Criterios de calidad

Cada formato nuevo debe tener:

- detección segura;
- errores visibles;
- tests de carga;
- tests de navegación;
- posición restaurable;
- clamping de posiciones inválidas;
- escritura atómica del progreso;
- validación con `cargo fmt --check`;
- validación con `cargo test`;
- validación con `cargo build`;
- validación visual en terminal real cuando use gráficos.

## Estado actual

- EPUB: soportado.
- PDF: objetivo de la siguiente integración grande.
- DJVU: planificado.
- DOCX: planificado para una fase futura.
- HTML independiente: posible.
- Markdown independiente: posible, no prioritario.
