/**
 * Pairing comparison emoji, as Noli shows them.
 *
 * The Mesh helper reports a pairing's 64 TLS-exporter bits as lowercase `xxxx-xxxx-xxxx-xxxx`,
 * computed on each device and never sent. Read big-endian, the bits are ten 6-bit indices and a
 * final 4-bit one into the Matrix SAS emoji table (the Matrix specification's
 * `data-definitions/sas-emoji.json`, Apache-2.0), so no bit is lost and both Noli and this app
 * show the same 11 emoji for one code.
 */
const SAS_EMOJI = [
  ["🐶", "Dog"],
  ["🐱", "Cat"],
  ["🦁", "Lion"],
  ["🐎", "Horse"],
  ["🦄", "Unicorn"],
  ["🐷", "Pig"],
  ["🐘", "Elephant"],
  ["🐰", "Rabbit"],
  ["🐼", "Panda"],
  ["🐓", "Rooster"],
  ["🐧", "Penguin"],
  ["🐢", "Turtle"],
  ["🐟", "Fish"],
  ["🐙", "Octopus"],
  ["🦋", "Butterfly"],
  ["🌷", "Flower"],
  ["🌳", "Tree"],
  ["🌵", "Cactus"],
  ["🍄", "Mushroom"],
  ["🌏", "Globe"],
  ["🌙", "Moon"],
  ["☁\u{FE0F}", "Cloud"],
  ["🔥", "Fire"],
  ["🍌", "Banana"],
  ["🍎", "Apple"],
  ["🍓", "Strawberry"],
  ["🌽", "Corn"],
  ["🍕", "Pizza"],
  ["🎂", "Cake"],
  ["❤\u{FE0F}", "Heart"],
  ["😀", "Smiley"],
  ["🤖", "Robot"],
  ["🎩", "Hat"],
  ["👓", "Glasses"],
  ["🔧", "Spanner"],
  ["🎅", "Santa"],
  ["👍", "Thumbs Up"],
  ["☂\u{FE0F}", "Umbrella"],
  ["⌛", "Hourglass"],
  ["⏰", "Clock"],
  ["🎁", "Gift"],
  ["💡", "Light Bulb"],
  ["📕", "Book"],
  ["✏\u{FE0F}", "Pencil"],
  ["📎", "Paperclip"],
  ["✂\u{FE0F}", "Scissors"],
  ["🔒", "Lock"],
  ["🔑", "Key"],
  ["🔨", "Hammer"],
  ["☎\u{FE0F}", "Telephone"],
  ["🏁", "Flag"],
  ["🚂", "Train"],
  ["🚲", "Bicycle"],
  ["✈\u{FE0F}", "Aeroplane"],
  ["🚀", "Rocket"],
  ["🏆", "Trophy"],
  ["⚽", "Ball"],
  ["🎸", "Guitar"],
  ["🎺", "Trumpet"],
  ["🔔", "Bell"],
  ["⚓", "Anchor"],
  ["🎧", "Headphones"],
  ["📁", "Folder"],
  ["📌", "Pin"],
] as const;

export interface ComparisonEmoji {
  readonly emoji: string;
  readonly name: string;
}

/**
 * The 11 emoji for `code`, or null for anything but the exact lowercase form: a malformed code
 * must never look comparable.
 */
export function comparisonEmoji(code: string): ReadonlyArray<ComparisonEmoji> | null {
  if (!/^[0-9a-f]{4}(?:-[0-9a-f]{4}){3}$/.test(code)) return null;
  const bits = BigInt(`0x${code.replaceAll("-", "")}`);
  const indices = [
    ...Array.from({ length: 10 }, (_, group) => Number((bits >> BigInt(58 - 6 * group)) & 63n)),
    Number(bits & 15n),
  ];
  return indices.map((index) => {
    const [emoji, name] = SAS_EMOJI[index]!;
    return { emoji, name };
  });
}
