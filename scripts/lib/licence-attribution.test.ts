import { expect, it } from "vite-plus/test";

import { licenceAttributionSpans, licenceRecords, withinSpans } from "./licence-attribution.ts";

const FORK = "https://github.com/pingdotgg/react-native-screens/tree/t3/main";
const manifest = `module.exports = ${JSON.stringify({
  schemaVersion: 1,
  entries: [
    { name: "react-native-screens", sourceUrl: FORK, version: "5.0.0-t3.63" },
    { name: "an-unversioned-copy", sourceUrl: `${FORK}/vendor`, version: null },
    { name: "a-custom-notice", sourceUrl: null, version: "1.0.0" },
    { name: "not-a-url", sourceUrl: "pingdotgg", version: "1.0.0" },
  ],
})};\n`;

/** Whether the first (or last) `pingdotgg` in `bundle` is licence attribution. */
const exempt = (bundle: string, which: "first" | "last" = "first") => {
  const index = which === "first" ? bundle.indexOf("pingdotgg") : bundle.lastIndexOf("pingdotgg");
  expect(index).toBeGreaterThanOrEqual(0);
  return withinSpans(
    index,
    "pingdotgg".length,
    licenceAttributionSpans(bundle, licenceRecords(manifest)),
  );
};

it("reads the generated manifest's records", () => {
  expect(licenceRecords(manifest).size).toBe(2);
  expect(() => licenceRecords("module.exports = {};")).toThrow("no entries");
  expect(() => licenceRecords("null")).toThrow("no entries");
  expect(
    licenceRecords(JSON.stringify({ entries: [{ sourceUrl: FORK, version: "1" }] })).size,
  ).toBe(1);
});

it("exempts a licence record's sourceUrl, as the minifier or JSON writes it", () => {
  expect(exempt(`{name:"react-native-screens",sourceUrl:"${FORK}",version:"5.0.0-t3.63"}`)).toBe(
    true,
  );
  expect(
    exempt(`{"name":"react-native-screens","sourceUrl":"${FORK}","version":"5.0.0-t3.63"}`),
  ).toBe(true);
  expect(exempt(`{name:"an-unversioned-copy",sourceUrl:"${FORK}/vendor",version:null}`)).toBe(true);
});

it("still fails the same name anywhere else in a bundle", () => {
  expect(exempt(`const link="${FORK}";`)).toBe(false);
  expect(exempt(`{homepage:"${FORK}",version:"5.0.0-t3.63"}`)).toBe(false);
  expect(exempt(`{sourceUrl:"https://github.com/pingdotgg/t3code",version:"5.0.0-t3.63"}`)).toBe(
    false,
  );
  expect(exempt(`{xsourceUrl:"${FORK}",version:"5.0.0-t3.63"}`)).toBe(false);
  // Not a record: no version, another entry's version, a version that goes on, or the record's
  // fields inside a string with no field before them.
  expect(exempt(`{sourceUrl:"${FORK}"}`)).toBe(false);
  expect(exempt(`{sourceUrl:"${FORK}",version:"1.0.0"}`)).toBe(false);
  expect(exempt(`{sourceUrl:"${FORK}",version:"5.0.0-t3.63"+suffix}`)).toBe(false);
  expect(exempt(`const banner='sourceUrl:"${FORK}",version:"5.0.0-t3.63"';`)).toBe(false);
  expect(exempt(`cond ? sourceUrl : "${FORK}"`)).toBe(false);
  expect(exempt(`{"not-sourceUrl":"${FORK}","version":"5.0.0-t3.63"}`)).toBe(false);
  expect(exempt(`{name:"not-a-url",sourceUrl:"pingdotgg",version:"1.0.0"}`)).toBe(false);
  expect(exempt(`{sourceUrl:"${FORK}",version:"5.0.0-t3.63"} // pingdotgg`, "last")).toBe(false);
  // An unclosed quote ends at its line, so the real record after it is still found.
  expect(exempt(`{sourceUrl:"open\n,sourceUrl:"${FORK}",version:"5.0.0-t3.63"}`, "last")).toBe(
    true,
  );
});
