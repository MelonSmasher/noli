#include <algorithm>
#include <array>
#include <cassert>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <vector>
#include "../deps/boringssl/ssl/noli_extension_order.h"

int main() {
  // Exercise every boundary, not just the selected partial profile. Guard bytes
  // catch writes independently of ASan; the harness includes the production helper.
  for (size_t count = 0; count <= 64; ++count) {
    std::vector<uint16_t> ids(count);
    for (size_t i = 0; i < count; ++i) ids[i] = static_cast<uint16_t>(100 + i);
    for (size_t specified = 0; specified <= count; ++specified) {
      std::vector<uint16_t> order;
      for (size_t i = 0; i < specified; ++i) {
        order.push_back(ids[count - i - 1]);
        order.push_back(ids[count - i - 1]); // duplicate
        order.push_back(65000); // unknown
      }
      for (bool shuffle : {false, true}) {
        for (uint32_t seed : {0u, 1u, 2u, UINT32_MAX}) {
          std::array<uint8_t, 66> output;
          output.fill(0xee);
          size_t calls = 0;
          auto rng = [&](uint32_t *word) {
            // First low value exercises rejection; subsequent max always accepts.
            *word = calls++ == 0 ? seed : UINT32_MAX;
            return true;
          };
          assert(noli_extension_order(ids.data(), count, order.data(), order.size(),
                                      shuffle, output.data() + 1, rng));
          assert(output[0] == 0xee && output[count + 1] == 0xee);
          std::vector<uint8_t> sorted(output.begin() + 1, output.begin() + count + 1);
          std::sort(sorted.begin(), sorted.end());
          for (size_t i = 0; i < count; ++i) assert(sorted[i] == i);
          for (size_t i = 0; i < specified; ++i) assert(output[i + 1] == count - i - 1);
          if (!shuffle || count - specified <= 1) assert(calls == 0);
          if (!shuffle) {
            for (size_t i = specified; i < count; ++i) assert(output[i + 1] == i - specified);
          }
        }
      }
    }
  }
  const uint16_t ids[] = {10, 20};
  uint8_t output[2];
  assert(!noli_extension_order(ids, 2, nullptr, 0, true, output,
                              [](uint32_t *) { return false; }));
  // rem2 must permit BOTH staying put and exchanging positions.
  for (uint32_t seed : {0u, 1u}) {
    assert(noli_extension_order(ids, 2, nullptr, 0, true, output,
                                [=](uint32_t *word) { *word = seed; return true; }));
    assert(output[1] == seed);
  }
  puts("NOLI_EXTENSION_ORDER_OK");
}
