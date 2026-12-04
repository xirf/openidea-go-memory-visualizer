# Go Memory Layout Visualizer for OpenIDEA

Interactive Go struct memory layout visualizer, 64-byte cache-line & Go GC `ptrdata` analyzer, and one-click field optimizer built natively for [OpenIDEA](https://github.com/l0ng-ai/openidea).

Inspired by [1rhino2/go-memory-visualizer](https://github.com/1rhino2/go-memory-visualizer), redesigned around OpenIDEA / IntelliJ IDEA's design system and expanded with Go-runtime-aware diagnostics.

## Features

- **In-Editor Annotations & Styled Decorations:** Inline inlay hints (`[0..8] 8B`, `+7B pad`, `40B · 65% packed · save 8B`) and subtle translucent padding highlights.
- **Rich Markdown Hover:** Hover over any struct or field for exact byte offsets, alignment, padding, heap size class, GC `ptrdata`, cache-line crossings, and an ASCII byte map.
- **One-Click Optimization & Native Diff Preview:**
  - CodeLenses (`Optimize layout (save 8B)`, `Memory map`) and Quick Fixes (`Alt+Enter`) rewrite struct fields cleanly while preserving comments, struct tags, multi-name declarations, and inline structs.
  - Open OpenIDEA's native Diff Viewer (`Go Memory: Preview Optimization Diff`) before applying changes.
- **Go Runtime-Aware Extras:**
  - **GC `ptrdata` Optimization (`Size + GC` strategy):** Places pointer-bearing fields before non-pointer scalars of equal alignment to shrink the Go garbage collector scan prefix.
  - **Go Heap Size Class:** Shows the actual Go runtime `sizeclasses.go` allocation bucket (`32B`, `48B`, `64B`, etc.).
  - **Trailing Zero-Sized Field Trap Detection:** Flags structs ending in `struct{}` or `[0]T` that trigger Go's `+1B + align` tail padding rule.
  - **64-Byte Cache-Line & False-Sharing Analysis:** Flags multi-line spans, straddling fields, and `sync.Mutex` / `atomic.*` fields sharing cache lines with mutable fields.
  - **Same-Package Type Resolution:** Resolves referenced structs, aliases, interfaces, and integer constants across sibling `.go` files in the same package.
- **IntelliJ-Native Tool Window (`Go Memory Layout`):**
  - **Inspector:** Struct selector, KPI strip, optional interactive byte grid (`Before` / `After` / `Side-by-Side` / `ASCII`) with hover cross-highlighting, field breakdown table, and slice RAM impact estimator (`1K`–`10M` elements).
  - **Compare Arch:** Side-by-side comparison across `amd64`, `arm64`, `386`, `arm`, and `wasm`.
  - **Workspace:** Scan all `.go` files in the project, filter by optimization or multi-cache-line structs, jump straight to definitions, and export Markdown / JSON / CSV reports.

## Build, Test, and Link Locally

```bash
# Run unit and MockHost integration tests
cargo test

# Build dist/plugin.wasm and validate manifest, icons, schema, and web assets
openidea-plugin build

# Link into your local OpenIDEA installation
openidea-plugin link .
```

Try opening `examples/demo.go` in OpenIDEA after linking to explore every feature.

## License

MIT — see [LICENSE](LICENSE).
