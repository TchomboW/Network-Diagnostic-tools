package utils

import (
	"context"
	"fmt"
	"hash/fnv"
	"net"
	"sync"
	"time"
)

// DNSCacheEntry represents a cached DNS resolution result
type DNSCacheEntry struct {
	IP        string
	TTL       time.Duration
	Timestamp time.Time
}

// cacheShard is an internal structure for a single locked piece of the cache
type cacheShard struct {
	mu      sync.RWMutex
	entries map[string]DNSCacheEntry
}

// DNSCache provides thread-safe, sharded DNS caching to reduce lock contention.
// It is silent by design: callers own all output (the debug Printfs that used
// to live here were removed 2026-12-08 when the cache was wired into cmd/main).
type DNSCache struct {
	shards      []*cacheShard
	numShards   int
	defaultTTL  time.Duration
	ctx         context.Context
	cancel      context.CancelFunc
	cleanupDone chan struct{} // closed when cleanup goroutine exits
}

// NewDNSCache creates a new sharded DNS cache instance
func NewDNSCache() *DNSCache {
	const shardCount = 16 // Power of 2 is ideal for distribution
	ctx, cancel := context.WithCancel(context.Background())
	dc := &DNSCache{
		numShards:   shardCount,
		shards:      make([]*cacheShard, shardCount),
		defaultTTL:  time.Second * 60, // Default 1 minute
		ctx:         ctx,
		cancel:      cancel,
		cleanupDone: make(chan struct{}),
	}

	for i := 0; i < shardCount; i++ {
		dc.shards[i] = &cacheShard{
			entries: make(map[string]DNSCacheEntry),
		}
	}

	// Start background cleanup goroutine to remove expired entries every 30s
	go dc.cleanupLoop()

	return dc
}

// cleanupLoop periodically removes expired DNS cache entries
func (dc *DNSCache) cleanupLoop() {
	defer close(dc.cleanupDone)
	ticker := time.NewTicker(30 * time.Second)
	defer ticker.Stop()

	for {
		select {
		case <-dc.ctx.Done():
			return
		case <-ticker.C:
			dc.cleanupExpired()
		}
	}
}

// cleanupExpired removes expired entries from all shards
func (dc *DNSCache) cleanupExpired() {
	now := time.Now()
	for _, shard := range dc.shards {
		shard.mu.Lock()
		for host, entry := range shard.entries {
			if now.Sub(entry.Timestamp) > entry.TTL {
				delete(shard.entries, host)
			}
		}
		shard.mu.Unlock()
	}
}

// Close stops the background cleanup goroutine
func (dc *DNSCache) Close() {
	dc.cancel()
	<-dc.cleanupDone
}

// getShardIndex calculates the index for a given hostname using FNV-1a hash
func (dc *DNSCache) getShardIndex(hostname string) int {
	h := fnv.New32a()
	h.Write([]byte(hostname))
	return int(h.Sum32()) % dc.numShards
}

// SetTTL configures the default time-to-live for all new entries
func (dc *DNSCache) SetTTL(ttl time.Duration) {
	dc.defaultTTL = ttl
}

// GetTTL returns the current configured TTL
func (dc *DNSCache) GetTTL() time.Duration {
	return dc.defaultTTL
}

// Resolve returns the IP for hostname, using the cache when fresh.
// On miss/expiry it performs a lookup and stores the result.
func (dc *DNSCache) Resolve(hostname string) (string, bool) {
	idx := dc.getShardIndex(hostname)
	shard := dc.shards[idx]

	shard.mu.RLock()
	entry, exists := shard.entries[hostname]
	shard.mu.RUnlock()

	if exists && time.Since(entry.Timestamp) <= entry.TTL {
		return entry.IP, true
	}
	return dc.performLookup(hostname)
}

// IsCached reports whether hostname currently has a fresh cache entry
func (dc *DNSCache) IsCached(hostname string) bool {
	shard := dc.shards[dc.getShardIndex(hostname)]
	shard.mu.RLock()
	entry, exists := shard.entries[hostname]
	shard.mu.RUnlock()
	return exists && time.Since(entry.Timestamp) <= entry.TTL
}

// performLookup performs a fresh DNS resolution and caches the result
func (dc *DNSCache) performLookup(hostname string) (string, bool) {
	ipAddr, err := net.ResolveIPAddr("ip4", hostname)
	if err != nil {
		return "", false
	}

	newEntry := DNSCacheEntry{
		IP:        ipAddr.IP.String(),
		TTL:       dc.defaultTTL,
		Timestamp: time.Now(),
	}

	idx := dc.getShardIndex(hostname)
	shard := dc.shards[idx]

	shard.mu.Lock()
	shard.entries[hostname] = newEntry
	shard.mu.Unlock()

	return ipAddr.IP.String(), true
}

// Clear removes a specific DNS entry from its corresponding shard
func (dc *DNSCache) Clear(hostname string) {
	idx := dc.getShardIndex(hostname)
	shard := dc.shards[idx]

	shard.mu.Lock()
	delete(shard.entries, hostname)
	shard.mu.Unlock()
}

// ClearAll removes all cached DNS entries
func (dc *DNSCache) ClearAll() {
	for _, shard := range dc.shards {
		shard.mu.Lock()
		shard.entries = make(map[string]DNSCacheEntry)
		shard.mu.Unlock()
	}
}

// GetStats returns current cache statistics for monitoring/debugging
func (dc *DNSCache) GetStats() map[string]interface{} {
	totalEntries := 0
	expiredCount := 0

	for _, shard := range dc.shards {
		shard.mu.RLock()
		count := len(shard.entries)
		totalEntries += count
		for _, entry := range shard.entries {
			if time.Since(entry.Timestamp) > entry.TTL {
				expiredCount++
			}
		}
		shard.mu.RUnlock()
	}

	hitRate := 0.0
	if totalEntries > 0 {
		hitRate = (100.0 * float64(totalEntries-expiredCount)) / float64(totalEntries)
	}

	return map[string]interface{}{
		"total_entries": totalEntries,
		"expired_count": expiredCount,
		"hit_rate":      fmt.Sprintf("%.2f%%", hitRate),
	}
}

// GetActiveEntries returns all currently valid (non-expired) DNS cache entries
func (dc *DNSCache) GetActiveEntries() map[string]string {
	active := make(map[string]string)
	for _, shard := range dc.shards {
		shard.mu.RLock()
		for host, entry := range shard.entries {
			if time.Since(entry.Timestamp) <= entry.TTL {
				active[host] = entry.IP
			}
		}
		shard.mu.RUnlock()
	}
	return active
}
