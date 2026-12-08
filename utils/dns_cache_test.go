// utils/dns_cache_test.go — tests for the sharded DNS cache.
//
// Rewritten 2026-12-08 against the real API (the old file referenced
// GetEntry/String methods that never existed and encoded inverted TTL
// semantics). All hosts are IP literals so the suite is deterministic
// and offline: net.ResolveIPAddr parses literals without touching DNS.
package utils

import (
	"sync"
	"testing"
	"time"
)

func TestStatsAndTTL(t *testing.T) {
	cache := NewDNSCache()
	defer cache.Close()

	if stats := cache.GetStats(); stats["total_entries"].(int) != 0 {
		t.Errorf("expected empty cache, got %v", cache.GetStats())
	}

	ttl := 30 * time.Second
	cache.SetTTL(ttl)
	if cache.GetTTL() != ttl {
		t.Errorf("GetTTL = %v, want %v", cache.GetTTL(), ttl)
	}
}

func TestResolveCacheHit(t *testing.T) {
	cache := NewDNSCache()
	defer cache.Close()

	ip, ok := cache.Resolve("8.8.8.8")
	if !ok || ip != "8.8.8.8" {
		t.Fatalf("Resolve(8.8.8.8) = %q, %v; want 8.8.8.8, true", ip, ok)
	}
	if !cache.IsCached("8.8.8.8") {
		t.Error("IsCached = false after successful resolve")
	}

	ip2, ok2 := cache.Resolve("8.8.8.8")
	if !ok2 || ip2 != ip {
		t.Errorf("second Resolve = %q, %v; want same IP from cache", ip2, ok2)
	}

	active := cache.GetActiveEntries()
	if len(active) != 1 || active["8.8.8.8"] != "8.8.8.8" {
		t.Errorf("GetActiveEntries = %v; want {8.8.8.8: 8.8.8.8}", active)
	}
	if stats := cache.GetStats(); stats["total_entries"].(int) != 1 {
		t.Errorf("stats total_entries = %v; want 1", stats["total_entries"])
	}
}

func TestTTLExpiration(t *testing.T) {
	cache := NewDNSCache()
	defer cache.Close()
	cache.SetTTL(50 * time.Millisecond)

	if _, ok := cache.Resolve("1.1.1.1"); !ok {
		t.Fatal("initial resolve failed")
	}
	if !cache.IsCached("1.1.1.1") {
		t.Fatal("entry should be cached before expiry")
	}

	time.Sleep(80 * time.Millisecond) // > TTL

	if cache.IsCached("1.1.1.1") {
		t.Error("entry should be expired after TTL")
	}
	// Resolve's bool means "resolved successfully" — a fresh lookup after
	// expiry still returns true, it just re-populates the entry.
	ip, ok := cache.Resolve("1.1.1.1")
	if !ok || ip != "1.1.1.1" {
		t.Errorf("post-expiry Resolve = %q, %v; want fresh lookup success", ip, ok)
	}
	if !cache.IsCached("1.1.1.1") {
		t.Error("entry should be re-cached after fresh lookup")
	}
}

func TestClearOperations(t *testing.T) {
	cache := NewDNSCache()
	defer cache.Close()

	for _, h := range []string{"8.8.8.8", "1.1.1.1", "9.9.9.9"} {
		if _, ok := cache.Resolve(h); !ok {
			t.Fatalf("resolve %s failed", h)
		}
	}
	if n := len(cache.GetActiveEntries()); n != 3 {
		t.Fatalf("expected 3 entries, got %d", n)
	}

	cache.Clear("8.8.8.8")
	if n := len(cache.GetActiveEntries()); n != 2 {
		t.Errorf("expected 2 entries after Clear, got %d", n)
	}
	if cache.IsCached("8.8.8.8") {
		t.Error("cleared entry still cached")
	}

	cache.ClearAll()
	if n := len(cache.GetActiveEntries()); n != 0 {
		t.Errorf("expected 0 entries after ClearAll, got %d", n)
	}
}

func TestResolveFailureNotCached(t *testing.T) {
	cache := NewDNSCache()
	defer cache.Close()

	ip, ok := cache.Resolve("nonexistent.invalid.domain")
	if ok || ip != "" {
		t.Errorf("Resolve of invalid host = %q, %v; want empty, false", ip, ok)
	}
	if cache.IsCached("nonexistent.invalid.domain") {
		t.Error("failed lookups must not be cached")
	}
	if stats := cache.GetStats(); stats["total_entries"].(int) != 0 {
		t.Error("failed lookups must not create entries")
	}
}

// TestConcurrentAccess hammers the cache from many goroutines; run with
// -race to verify the sharded locking. Phase 1 asserts a stable final
// count; the write path (Clear) runs after the read storm so the
// assertion is deterministic.
func TestConcurrentAccess(t *testing.T) {
	cache := NewDNSCache()
	defer cache.Close()

	var wg sync.WaitGroup
	for i := 0; i < 10; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for j := 0; j < 50; j++ {
				cache.Resolve("8.8.8.8")
				cache.IsCached("8.8.8.8")
				cache.GetStats()
				cache.GetActiveEntries()
			}
		}()
	}
	wg.Wait()

	if stats := cache.GetStats(); stats["total_entries"].(int) != 1 {
		t.Fatalf("expected exactly 1 entry after concurrent access, got %v", stats["total_entries"])
	}

	cache.Clear("8.8.8.8")
	if n := len(cache.GetActiveEntries()); n != 0 {
		t.Errorf("expected 0 entries after Clear, got %d", n)
	}
}

func BenchmarkResolveHitPath(b *testing.B) {
	cache := NewDNSCache()
	defer cache.Close()
	if _, ok := cache.Resolve("8.8.8.8"); !ok {
		b.Fatal("setup resolve failed")
	}
	b.ResetTimer()
	for i := 0; i < b.N; i++ {
		if _, ok := cache.Resolve("8.8.8.8"); !ok {
			b.Fatal("cache hit path failed")
		}
	}
}
