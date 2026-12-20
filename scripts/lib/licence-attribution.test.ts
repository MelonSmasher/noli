import { expect, it } from "vite-plus/test";

import { licenceAttributionSpans, licenceRecords, withinSpans } from "./licence-attribution.ts";

const FORK = "https://github.com/pingdotgg/react-native-screens/tree/t3/main";
const manifest = `module.exports = ${JSON.stringify({
  schemaVersion: 1,
  entries: [
    { name: "react-native-screens", sourceUrl: FORK, version: "5.0.0-t3.63" },
    { name: "an-unversioned-copy", sourceUrl: `${FORK}/vendor`, version: null },
    { name: "a-custom-notice", sourceUrl: null, version: "1.0.0" },
  ],
})};\n`;

/** Whether the first match of `name` in `bundle` is licence attribution. */
const exempt = (bundle: string, name = "pingdotgg") =>
  withinSpans(
    bundle.indexOf(name),
    name.length,
    licenceAttributionSpans(bundle, licenceRecords(manifest)),
  );

it("reads the generated manifest's records", () => {
  expect(licenceRecords(manifest).size).toBe(2);
  expect(() => licenceRecords("module.exports = {};")).toThrow("not a licence manifest");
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
  // Not a record: no version, another entry's version, or the record's text inside a string.
  expect(exempt(`{sourceUrl:"${FORK}"}`)).toBe(false);
  expect(exempt(`{sourceUrl:"${FORK}",version:"1.0.0"}`)).toBe(false);
  expect(exempt(`const banner='sourceUrl:"${FORK}",version:"5.0.0-t3.63"';`)).toBe(false);
  const bundle = `{sourceUrl:"${FORK}",version:"5.0.0-t3.63"} // pingdotgg`;
  const spans = licenceAttributionSpans(bundle, licenceRecords(manifest));
  expect(withinSpans(bundle.lastIndexOf("pingdotgg"), "pingdotgg".length, spans)).toBe(false);
});
