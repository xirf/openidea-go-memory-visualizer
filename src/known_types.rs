use crate::types::{Architecture, TypeInfo};

/// Known standard library and popular Go ecosystem types whose layouts are stable.
///
/// Covers `time`, `sync`, `sync/atomic`, `context`, `bytes`, `strings`,
/// `database/sql`, `net/netip`, `encoding/json`, and standard Go interfaces.
pub fn lookup_known_type(type_name: &str, arch: Architecture) -> Option<TypeInfo> {
    let p = arch.pointer_size();
    let a64 = arch.align64();

    // Strip generic instantiations like `atomic.Pointer[MyNode]` -> `atomic.Pointer`.
    let base = strip_generic_args(type_name.trim());

    let (size, alignment, has_pointer) = match base {
        // time
        "time.Time" => (8 + 8 + p, a64, true), // wall uint64 + ext int64 + loc *Location
        "time.Duration" => (8, a64, false),
        "time.Location" => (p, p, true),

        // sync
        "sync.Mutex" => (8, 4, false),           // state int32 + sema uint32
        "sync.RWMutex" => (24, 4, false),        // w Mutex + 4 * uint32
        "sync.WaitGroup" => (16, 8, false),      // atomic.Uint64 (align64=8) + uint32 + pad
        "sync.Once" => (12, 4, false),           // done atomic.Uint32 + Mutex
        "sync.Cond" => (p * 2 + 8 + p * 3 + p, p, true),
        "sync.Pool" => (p + p * 2 + p + p, p, true),
        "sync.Map" => (12usize.div_ceil(p) * p + p * 4, p, true),

        // sync/atomic
        "atomic.Bool" | "atomic.Int32" | "atomic.Uint32" => (4, 4, false),
        // atomic.Int64/Uint64 carry noCopy + align64 so they are 8-aligned even on 32-bit.
        "atomic.Int64" | "atomic.Uint64" => (8, 8, false),
        "atomic.Uintptr" => (p, p, false),
        "atomic.Pointer" => (p, p, true),
        "atomic.Value" => (p * 2, p, true),

        // context / json / strings / bytes
        "context.Context" => (p * 2, p, true),
        "json.RawMessage" => (p * 3, p, true),
        "bytes.Buffer" => (p * 5, p, true),
        "strings.Builder" => (p + p * 3, p, true),

        // database/sql null types
        "sql.NullString" => (p * 2 + p, p, true), // string + bool (+ pad)
        "sql.NullInt64" | "sql.NullFloat64" => (8 + a64, a64, false),
        "sql.NullInt32" => (8, 4, false),
        "sql.NullInt16" => (4, 2, false),
        "sql.NullByte" | "sql.NullBool" => (2, 1, false),
        "sql.NullTime" => {
            // time.Time (16 + p) + Valid bool -> aligned to a64
            let raw = 16 + p + 1;
            let aligned = raw.div_ceil(a64) * a64;
            (aligned, a64, true)
        }

        // net/netip & uuid
        "netip.Addr" => (16 + p, a64, true),     // addr uint128 + z *intern.Value
        "netip.AddrPort" => (16 + p + a64, a64, true),
        "netip.Prefix" => (16 + p + a64, a64, true),
        "uuid.UUID" => (16, 1, false), // [16]byte

        // Built-in and standard library interface values (2 machine words: tab + data).
        "error"
        | "any"
        | "io.Reader"
        | "io.Writer"
        | "io.Closer"
        | "io.Seeker"
        | "io.ReadCloser"
        | "io.WriteCloser"
        | "io.ReadWriter"
        | "io.ReadWriteCloser"
        | "io.ReadSeeker"
        | "io.ReaderAt"
        | "io.WriterAt"
        | "io.ByteReader"
        | "io.ByteWriter"
        | "io.RuneReader"
        | "io.StringWriter"
        | "fmt.Stringer"
        | "fmt.Formatter"
        | "sort.Interface"
        | "sync.Locker"
        | "http.Handler"
        | "http.ResponseWriter"
        | "http.RoundTripper"
        | "http.CookieJar"
        | "net.Conn"
        | "net.Listener"
        | "net.Addr"
        | "encoding.BinaryMarshaler"
        | "encoding.TextMarshaler"
        | "json.Marshaler"
        | "json.Unmarshaler"
        | "sql.Scanner"
        | "driver.Valuer"
        | "reflect.Type"
        | "hash.Hash"
        | "hash.Hash32"
        | "hash.Hash64"
        | "slog.Handler"
        | "fs.File"
        | "fs.FS"
        | "fs.FileInfo"
        | "fs.DirEntry"
        | "rand.Source" => (p * 2, p, true),

        _ => return None,
    };

    Some(TypeInfo { size, alignment, has_pointer, is_unknown: false })
}

pub fn is_sync_or_atomic(type_name: &str) -> bool {
    let base = strip_generic_args(type_name.trim());
    matches!(
        base,
        "sync.Mutex"
            | "sync.RWMutex"
            | "sync.WaitGroup"
            | "sync.Once"
            | "sync.Cond"
            | "atomic.Bool"
            | "atomic.Int32"
            | "atomic.Uint32"
            | "atomic.Int64"
            | "atomic.Uint64"
            | "atomic.Uintptr"
            | "atomic.Pointer"
            | "atomic.Value"
    )
}

pub fn strip_generic_args(type_name: &str) -> &str {
    if let Some(idx) = type_name.find('[') {
        if !type_name.starts_with('[') && type_name.ends_with(']') {
            return type_name[..idx].trim();
        }
    }
    type_name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_types_respect_32_vs_64_bit() {
        let t64 = lookup_known_type("time.Time", Architecture::Amd64).unwrap();
        assert_eq!((t64.size, t64.alignment, t64.has_pointer), (24, 8, true));

        let t32 = lookup_known_type("time.Time", Architecture::I386).unwrap();
        assert_eq!((t32.size, t32.alignment, t32.has_pointer), (20, 4, true));

        let atom64_on_386 = lookup_known_type("atomic.Int64", Architecture::I386).unwrap();
        assert_eq!((atom64_on_386.size, atom64_on_386.alignment, atom64_on_386.has_pointer), (8, 8, false));

        let ptr = lookup_known_type("atomic.Pointer[Node]", Architecture::Amd64).unwrap();
        assert_eq!((ptr.size, ptr.alignment, ptr.has_pointer), (8, 8, true));

        let buf = lookup_known_type("bytes.Buffer", Architecture::Arm64).unwrap();
        assert_eq!((buf.size, buf.alignment), (40, 8));

        let smap64 = lookup_known_type("sync.Map", Architecture::Arm64).unwrap();
        assert_eq!((smap64.size, smap64.alignment), (48, 8));

        let smap32 = lookup_known_type("sync.Map", Architecture::I386).unwrap();
        assert_eq!((smap32.size, smap32.alignment), (28, 4));
    }
}
