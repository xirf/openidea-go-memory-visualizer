package demo

import (
	"sync"
	"sync/atomic"
	"time"
)

// SparseEvent demonstrates classic Go struct padding waste (40B -> 32B)
// plus Go GC ptrdata optimization.
type SparseEvent struct {
	Active    bool      // 1B + 7B padding
	ID        uint64    // 8B
	Tag       uint8     // 1B + 7B padding
	Name      string    // 16B (contains pointer)
	CreatedAt time.Time // 24B (contains *time.Location)
}

// GcHeavyRecord has zero byte-size savings possible, OR benefits from
// moving pointer-bearing fields ahead of int64 scalars to shrink GC ptrdata.
type GcHeavyRecord struct {
	Timestamp int64  // 8B scalar
	Duration  int64  // 8B scalar
	Payload   []byte // 24B (pointer-bearing)
	Label     string // 16B (pointer-bearing)
}

// TrailingEmptyTrap demonstrates Go's trailing zero-sized field rule:
// a non-empty struct ending in struct{} gets +1B then aligns up to 8B!
type TrailingEmptyTrap struct {
	Count int64
	Done  struct{} // forces extra 8B tail padding if placed last!
}

// HotCounter demonstrates 64-byte cache-line spanning and false-sharing risk.
type HotCounter struct {
	Flag    bool
	Mu      sync.Mutex
	Hits    atomic.Int64
	Padding [48]byte
	Tail    int64
}
