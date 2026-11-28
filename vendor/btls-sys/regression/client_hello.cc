#include <openssl/ssl.h>
#include <openssl/bio.h>
#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <vector>

static uint16_t u16(const std::vector<uint8_t>& data, size_t at) {
  assert(at + 2 <= data.size());
  return uint16_t(data[at]) * 256 + data[at + 1];
}
struct Hello {
  std::vector<uint16_t> extensions;
  std::array<uint8_t, 32> random;
  size_t wire_size;
  size_t padding_length = 0;
};
static Hello hello(const std::vector<uint16_t>& order, bool shuffle, bool small = true) {
  SSL_CTX *ctx = SSL_CTX_new(TLS_client_method());
  assert(ctx);
  assert(SSL_CTX_set_min_proto_version(ctx, TLS1_2_VERSION));
  assert(SSL_CTX_set_max_proto_version(ctx, TLS1_3_VERSION));
  // Like upstream's small-ClientHello padding tests, keep PQ shares out of
  // this fixture. Its unpadded handshake is in the RFC7685 256..511 range,
  // so padding membership is invariant even when an empty extension is last.
  if (small) assert(SSL_CTX_set1_curves_list(ctx, "X25519"));
  SSL_CTX_set_grease_enabled(ctx, 0);
  SSL_CTX_set_permute_extensions(ctx, shuffle);
  SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, nullptr);
  assert(SSL_CTX_set_extension_order(ctx, order.data(), static_cast<int>(order.size())));
  SSL *ssl = SSL_new(ctx);
  assert(ssl && SSL_set_tlsext_host_name(ssl, "logical.test"));
  BIO *input = BIO_new(BIO_s_mem()), *output = BIO_new(BIO_s_mem());
  assert(input && output);
  BIO_set_mem_eof_return(input, -1);
  SSL_set_bio(ssl, input, output);
  SSL_set_connect_state(ssl);
  const int result = SSL_do_handshake(ssl);
  assert(result < 0 && SSL_get_error(ssl, result) == SSL_ERROR_WANT_READ);
  std::vector<uint8_t> bytes(BIO_pending(output));
  assert(BIO_read(output, bytes.data(), static_cast<int>(bytes.size())) == static_cast<int>(bytes.size()));
  assert(bytes.size() >= 44 && bytes[0] == 22 && bytes[5] == 1);
  assert(u16(bytes, 3) + 5 == bytes.size());
  Hello parsed;
  parsed.wire_size = bytes.size();
  std::copy_n(bytes.begin() + 11, 32, parsed.random.begin());
  size_t at = 43;
  assert(at < bytes.size());
  at += 1 + bytes[at]; // session ID
  at += 2 + u16(bytes, at); // ciphers
  assert(at < bytes.size());
  at += 1 + bytes[at]; // compression methods
  const size_t end = at + 2 + u16(bytes, at);
  assert(end == bytes.size());
  at += 2;
  while (at < end) {
    parsed.extensions.push_back(u16(bytes, at));
    const size_t length = u16(bytes, at + 2);
    at += 4 + length;
    assert(at <= end);
    if (parsed.extensions.back() == 21) {
      assert(at == end && length > 0); // no PSK in these fresh contexts
      assert(std::all_of(bytes.begin() + at - length, bytes.begin() + at,
                         [](uint8_t byte) { return byte == 0; }));
      parsed.padding_length = length;
    }
  }
  auto sorted = parsed.extensions;
  std::sort(sorted.begin(), sorted.end());
  assert(std::adjacent_find(sorted.begin(), sorted.end()) == sorted.end());
  SSL_free(ssl);
  SSL_CTX_free(ctx);
  return parsed;
}
int main() {
  const auto baseline = hello({}, false);
  const auto another = hello({}, false);
  assert(baseline.wire_size == 5 + 512 && baseline.padding_length > 0);
  assert(baseline.extensions == another.extensions);
  assert(baseline.random != another.random); // never freeze ClientHello randomness
  std::vector<std::vector<uint16_t>> cases = {
    {}, {0}, {51, 43, 13, 10, 0}, {51, 51, 65000, 43, 43, 0}, {65000}
  };
  // Exhaustive IDs make a full supported list (unknown IDs must be ignored).
  std::vector<uint16_t> full;
  for (uint32_t id = 0; id < 65536; ++id) full.push_back(static_cast<uint16_t>(id));
  cases.push_back(full);
  for (const auto &order : cases) {
    for (bool shuffle : {false, true}) {
      for (unsigned repeat = 0; repeat < 32; ++repeat) {
        const auto actual = hello(order, shuffle);
        assert(actual.wire_size == 5 + 512 && actual.padding_length > 0);
        auto sorted = actual.extensions, expected = baseline.extensions;
        std::sort(sorted.begin(), sorted.end());
        std::sort(expected.begin(), expected.end());
        assert(sorted == expected);
        size_t previous = 0;
        bool have_previous = false;
        std::array<bool, 65536> seen{};
        for (uint16_t id : order) {
          if (seen[id]) continue;
          seen[id] = true;
          // RFC7685 padding is appended outside kExtensions, not orderable.
          if (id == 21) continue;
          auto pos = std::find(actual.extensions.begin(), actual.extensions.end(), id);
          if (pos == actual.extensions.end()) continue;
          const size_t index = pos - actual.extensions.begin();
          if (have_previous) assert(index > previous);
          previous = index;
          have_previous = true;
        }
      }
    }
  }
  // Preserve the original large/PQ shape too, but explicitly control the
  // final table entry. Above the F5 size window, a final empty extension
  // requires one padding byte; a final non-empty extension requires none.
  // Full lists include every supported table entry, including disabled ones,
  // so neither control relies on the randomly shuffled remainder.
  auto expected = baseline.extensions;
  assert(expected.back() == 21);
  expected.pop_back();
  std::sort(expected.begin(), expected.end());
  const auto members = expected;
  for (uint16_t last : {uint16_t(43), uint16_t(23)}) {
    auto order = full;
    order.erase(std::find(order.begin(), order.end(), last));
    order.push_back(last);
    expected = members;
    auto last_pos = std::find(expected.begin(), expected.end(), last);
    assert(last_pos != expected.end());
    expected.erase(last_pos);
    expected.push_back(last);
    if (last == 23) expected.push_back(21);
    for (bool shuffle : {false, true}) {
      const auto actual = hello(order, shuffle, false);
      assert(actual.wire_size - 5 > 512);
      assert(actual.extensions == expected); // includes exact padding presence
      assert(actual.padding_length == (last == 23 ? 1u : 0u));
    }
  }
  puts("NOLI_CLIENT_HELLO_OK");
}
