import { expect, it } from "vite-plus/test";

import { licenceAttributionSpans, licenceSourceUrls, withinSpans } from "./licence-attribution.ts";

const FORK = "https://github.com/pingdotgg/react-native-screens/tree/t3/main";
const manifest = `module.exports = ${JSON.stringify({
  schemaVersion: 1,
  entries: [
    { name: "react-native-screens", sourceUrl: FORK },
    { name: "a-custom-notice", sourceUrl: null },
  ],
})};\n`;

/** Whether the first match of `name` in `bundle` is licence attribution. */
const exempt = (bundle: string, name = "pingdotgg") => {
  const index = bundle.indexOf(name);
  return withinSpans(
    index,
    name.length,
    licenceAttributionSpans(bundle, licenceSourceUrls(manifest)),
  );
};

it("reads the generated manifest's sourceUrls", () => {
  expect(licenceSourceUrls(manifest)).toEqual(new Set([FORK]));
  expect(() => licenceSourceUrls("module.exports = {};")).toThrow("not a licence manifest");
});

it("exempts a licence record's sourceUrl, as JavaScript or JSON writes it", () => {
  expect(exempt(`{name:"react-native-screens",sourceUrl:"${FORK}",version:"5.0.0"}`)).toBe(true);
  expect(exempt(`{"name":"react-native-screens","sourceUrl":"${FORK}"}`)).toBe(true);
});

it("still fails the same name anywhere else in a bundle", () => {
  // The same URL outside a sourceUrl field, another field, a URL the manifest doesn't list, and
  // a key that only ends in sourceUrl.
  expect(exempt(`const link="${FORK}";`)).toBe(false);
  expect(exempt(`{homepage:"${FORK}"}`)).toBe(false);
  expect(exempt(`{sourceUrl:"https://github.com/pingdotgg/t3code"}`)).toBe(false);
  expect(exempt(`{xsourceUrl:"${FORK}"}`)).toBe(false);
  // A second name after an exempt record is still found.
  const bundle = `{sourceUrl:"${FORK}"} // pingdotgg`;
  const spans = licenceAttributionSpans(bundle, licenceSourceUrls(manifest));
  expect(withinSpans(bundle.lastIndexOf("pingdotgg"), "pingdotgg".length, spans)).toBe(false);
});
