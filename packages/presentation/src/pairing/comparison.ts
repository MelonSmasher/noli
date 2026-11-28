// The emoji table is the Matrix specification's SAS emoji list
// (data-definitions/sas-emoji.json, Apache-2.0); see LICENSE in this directory.

/** One emoji of a pairing comparison: the picture and its English name. */
export type ComparisonEmoji = { readonly emoji: string; readonly name: string };

/** A row of the Matrix SAS emoji table. */
export type SasEmoji = ComparisonEmoji & { readonly index: number };

/** Emoji shown for one pairing: ten from 6 bits each, then one from the last 4 bits. */
export const COMPARISON_EMOJI_COUNT = 11;

/**
 * The 64 Matrix SAS emoji and their English names, in index order, as Element
 * and other Matrix clients show them. U+FE0F makes the seven text-default
 * symbols render as emoji.
 */
export const SAS_EMOJI: readonly SasEmoji[] = Object.freeze([
  { index: 0, emoji: "🐶", name: "Dog" },
  { index: 1, emoji: "🐱", name: "Cat" },
  { index: 2, emoji: "🦁", name: "Lion" },
  { index: 3, emoji: "🐎", name: "Horse" },
  { index: 4, emoji: "🦄", name: "Unicorn" },
  { index: 5, emoji: "🐷", name: "Pig" },
  { index: 6, emoji: "🐘", name: "Elephant" },
  { index: 7, emoji: "🐰", name: "Rabbit" },
  { index: 8, emoji: "🐼", name: "Panda" },
  { index: 9, emoji: "🐓", name: "Rooster" },
  { index: 10, emoji: "🐧", name: "Penguin" },
  { index: 11, emoji: "🐢", name: "Turtle" },
  { index: 12, emoji: "🐟", name: "Fish" },
  { index: 13, emoji: "🐙", name: "Octopus" },
  { index: 14, emoji: "🦋", name: "Butterfly" },
  { index: 15, emoji: "🌷", name: "Flower" },
  { index: 16, emoji: "🌳", name: "Tree" },
  { index: 17, emoji: "🌵", name: "Cactus" },
  { index: 18, emoji: "🍄", name: "Mushroom" },
  { index: 19, emoji: "🌏", name: "Globe" },
  { index: 20, emoji: "🌙", name: "Moon" },
  { index: 21, emoji: "☁\uFE0F", name: "Cloud" },
  { index: 22, emoji: "🔥", name: "Fire" },
  { index: 23, emoji: "🍌", name: "Banana" },
  { index: 24, emoji: "🍎", name: "Apple" },
  { index: 25, emoji: "🍓", name: "Strawberry" },
  { index: 26, emoji: "🌽", name: "Corn" },
  { index: 27, emoji: "🍕", name: "Pizza" },
  { index: 28, emoji: "🎂", name: "Cake" },
  { index: 29, emoji: "❤\uFE0F", name: "Heart" },
  { index: 30, emoji: "😀", name: "Smiley" },
  { index: 31, emoji: "🤖", name: "Robot" },
  { index: 32, emoji: "🎩", name: "Hat" },
  { index: 33, emoji: "👓", name: "Glasses" },
  { index: 34, emoji: "🔧", name: "Spanner" },
  { index: 35, emoji: "🎅", name: "Santa" },
  { index: 36, emoji: "👍", name: "Thumbs Up" },
  { index: 37, emoji: "☂\uFE0F", name: "Umbrella" },
  { index: 38, emoji: "⌛", name: "Hourglass" },
  { index: 39, emoji: "⏰", name: "Clock" },
  { index: 40, emoji: "🎁", name: "Gift" },
  { index: 41, emoji: "💡", name: "Light Bulb" },
  { index: 42, emoji: "📕", name: "Book" },
  { index: 43, emoji: "✏\uFE0F", name: "Pencil" },
  { index: 44, emoji: "📎", name: "Paperclip" },
  { index: 45, emoji: "✂\uFE0F", name: "Scissors" },
  { index: 46, emoji: "🔒", name: "Lock" },
  { index: 47, emoji: "🔑", name: "Key" },
  { index: 48, emoji: "🔨", name: "Hammer" },
  { index: 49, emoji: "☎\uFE0F", name: "Telephone" },
  { index: 50, emoji: "🏁", name: "Flag" },
  { index: 51, emoji: "🚂", name: "Train" },
  { index: 52, emoji: "🚲", name: "Bicycle" },
  { index: 53, emoji: "✈\uFE0F", name: "Aeroplane" },
  { index: 54, emoji: "🚀", name: "Rocket" },
  { index: 55, emoji: "🏆", name: "Trophy" },
  { index: 56, emoji: "⚽", name: "Ball" },
  { index: 57, emoji: "🎸", name: "Guitar" },
  { index: 58, emoji: "🎺", name: "Trumpet" },
  { index: 59, emoji: "🔔", name: "Bell" },
  { index: 60, emoji: "⚓", name: "Anchor" },
  { index: 61, emoji: "🎧", name: "Headphones" },
  { index: 62, emoji: "📁", name: "Folder" },
  { index: 63, emoji: "📌", name: "Pin" },
].map(row => Object.freeze(row)));

const CODE = /^[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}$/;

/**
 * The 11 emoji for a pairing comparison code (noli#328). Mesh Core shows the
 * 64 exporter bits as lowercase `xxxx-xxxx-xxxx-xxxx`; read big-endian they
 * become ten 6-bit indices and a final 4-bit one, so no bit is dropped and two
 * devices that agree on the code agree on every emoji. Each result is the
 * table's own frozen row. Anything else throws: a malformed code must never
 * look comparable.
 */
export function comparisonEmoji(code: string): SasEmoji[] {
  if (!CODE.test(code)) throw new Error("A pairing comparison code must be lowercase xxxx-xxxx-xxxx-xxxx hexadecimal.");
  const out: SasEmoji[] = [];
  let bits = 0, held = 0;
  for (const char of code) {
    if (char === "-") continue;
    held = (held << 4) | Number.parseInt(char, 16);
    bits += 4;
    if (bits >= 6) {
      bits -= 6;
      out.push(SAS_EMOJI[(held >> bits) & 63]!);
      held &= (1 << bits) - 1;
    }
  }
  // 64 bits: ten 6-bit groups leave 4, which index the first 16 emoji.
  out.push(SAS_EMOJI[held]!);
  return out;
}
