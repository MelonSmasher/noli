// Copyright 2026 Noli contributors. Licensed under the MIT license.
// Allocation-free extension ordering. Included within BoringSSL's bssl namespace.
#ifndef NOLI_EXTENSION_ORDER_H
#define NOLI_EXTENSION_ORDER_H

template <typename RandomWord>
static bool noli_extension_order(const uint16_t *ids, size_t count,
                                 const uint16_t *order, size_t order_len,
                                 bool shuffle, uint8_t *out,
                                 RandomWord random_word) {
  if (count > 255) return false;
  bool seen[255] = {};
  size_t offset = 0;
  for (size_t i = 0; i < order_len; ++i) {
    size_t j = 0;
    while (j < count && ids[j] != order[i]) ++j;
    if (j == count || seen[j]) continue;
    seen[j] = true;
    out[offset++] = static_cast<uint8_t>(j);
  }
  size_t next = offset;
  for (size_t i = 0; i < count; ++i) {
    if (!seen[i]) out[next++] = static_cast<uint8_t>(i);
  }
  // Ordered mode never consults randomness; full/rem0/rem1 lists need none.
  if (!shuffle) return true;
  for (size_t remaining = count - offset; remaining > 1; --remaining) {
    const uint32_t bound = static_cast<uint32_t>(remaining);
    // Rejection sampling avoids modulo bias, retaining the current position
    // among the possible choices. Every RNG failure aborts the handshake.
    const uint32_t threshold = (uint32_t(0) - bound) % bound;
    uint32_t word;
    do {
      if (!random_word(&word)) return false;
    } while (word < threshold);
    const size_t selected = offset + word % bound;
    const size_t last = offset + remaining - 1;
    const uint8_t tmp = out[last];
    out[last] = out[selected];
    out[selected] = tmp;
  }
  return true;
}
#endif
