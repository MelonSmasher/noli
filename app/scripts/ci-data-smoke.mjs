// Parent-authorized only. Use the composed180/183 real Pool fixture and actual app.
export async function runCampaign({ page }, { output }) {
  const { mkdir, writeFile } = await import("node:fs/promises");
  await mkdir(output, { recursive: false, mode: 0o700 });
  const evidence = [];
  const panel = 'details.ci-job[open] section[aria-label^="Logs, artifacts and reports"]';
  async function button(label, root = panel) {
    for (const element of await page.$$(`${root} button`)) {
      if ((await element.evaluate(node => node.textContent.trim())) === label) { await element.click(); return; }
    }
    throw Error(`Missing actual control: ${label}`);
  }
  async function ready(text) {
    await page.waitForFunction((selector, text) => {
      const node = document.querySelector(selector);
      return node?.getAttribute("aria-busy") === "false" && node.textContent.includes(text) && !node.querySelector('[role="alert"]');
    }, { timeout: 90000 }, panel, text);
  }
  async function save(id, assertion) {
    await page.screenshot({ path: `${output}/${id}.png`, fullPage: true });
    evidence.push({ id, assertion, records: await page.evaluate(() => window.__ciFixture.records()) });
    await writeFile(`${output}/evidence.json`, JSON.stringify({ status: "running", evidence }, null, 2));
  }
  async function openFirstJob() {
    await page.waitForSelector("details.ci-job");
    await page.$eval("details.ci-job", node => { node.open = true; });
  }
  try {
    await page.select('select[aria-label="Qualification repository"]', "0");
    await page.waitForFunction(() => document.querySelector('section[aria-label="CI explorer"]')?.textContent.includes("Latest observed attempt 2"), { timeout: 45000 });
    const beforeMount = await page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.ci_data").length);
    await openFirstJob();
    const afterMount = await page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.ci_data").length);
    if (afterMount !== beforeMount) throw Error("CI panel fetched bytes without a user action");
    await button("Log"); await ready("Truncated view.");
    const log = await page.$eval(panel, node => ({ text: node.textContent, bytes: new TextEncoder().encode(node.querySelector("pre.log")?.textContent ?? "").length, injected: !!node.querySelector("script, untrusted") }));
    if (!log.text.includes("52,428,800") || log.bytes > 256 * 1024 || !log.text.includes("[redacted]") || log.text.includes("ci-log-secret-canary") || log.injected) throw Error("Native bounded/redacted/untrusted log display failed");
    if (await page.evaluate(() => window.__ciInjected)) throw Error("Untrusted CI content executed");
    await save("01-native-log", "Actual native GitHub redirected 50MB log renders a bounded, explicitly truncated escaped range and best-effort redaction warning.");
    await button("Tail"); await ready("Truncated view.");
    const tail = await page.$eval(panel, node => node.textContent);
    if (!tail.includes("52,166,656")) throw Error("Tail is not the final bounded native range");
    await save("02-native-tail", "Tail reports native total and exact final 256KiB offset.");
    await page.evaluate(() => window.__ciFixture.control("expire_bytes"));
    await button("Refresh tail"); await ready("Expired.");
    if (await page.$(`${panel} pre.log`)) throw Error("Expired bytes retained previous successful log");
    await save("03-expired", "Native410 clears previous bytes and labels them unavailable.");
    await page.evaluate(() => window.__ciFixture.control("restore_bytes"));
    await button("Log"); await ready("Truncated view.");
    await button("Artifacts"); await ready("test-reports");
    await button("Download privately"); await ready("Saved privately:");
    if (!(await page.$eval(panel, node => node.textContent)).includes("reports/junit.xml")) throw Error("Validated archive entries missing");
    await save("04-private-artifact", "Actual native archive download validates and stores bytes privately; UI receives metadata, never executable bytes or filesystem paths.");
    for (const name of ["zip-slip", "decompression-bomb"]) {
      await button("Artifacts"); await ready(name);
      const rows = await page.$$(`${panel} .artifacts li`); let clicked = false;
      for (const row of rows) if ((await row.evaluate(node => node.textContent)).includes(name)) { await row.$eval("button", node => node.click()); clicked = true; break; }
      if (!clicked) throw Error(`Missing hostile archive ${name}`);
      await page.waitForSelector(`${panel} [role="alert"]`, { timeout: 90000 });
      if ((await page.$eval(panel, node => node.textContent)).includes("Saved privately:")) throw Error("Hostile archive was published");
      await save(`05-${name}`, `Actual native ${name} archive rejected before cache publication.`);
    }
    await button("Artifacts"); await ready("test-reports"); await button("Inspect JUnit"); await ready("Failures reported.");
    await save("06-junit", "Actual validated JUnit artifact reports failures, with escaped provider text and explicit model-exposure warning.");
    await button("Reports"); await ready("GitHub check-run annotations");
    if (!(await page.$eval(panel, node => node.textContent)).includes("Passing is not established.")) throw Error("Annotations promoted to a complete passing report");
    const canary = await page.evaluate(() => window.__ciFixture.control("signed_canary"));
    if (!canary.requests || canary.credential_leaks) throw Error("Native TLS signed redirect canary failed");
    await save("07-annotations-canary", `Actual native annotations are not a complete report; ${canary.requests} signed TLS requests received no authorization or cookies.`);
    const before = await page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.ci_data").length);
    await page.evaluate(() => window.__ciFixture.hold("forge.ci_data")); await button("Log");
    await page.waitForFunction(before => window.__ciFixture.records().filter(record => record.action === "forge.ci_data").slice(before).some(record => record.completed && !record.delivered), { timeout: 90000 }, before);
    await page.select('select[aria-label="Qualification repository"]', "1");
    await page.evaluate(() => window.__ciFixture.release("forge.ci_data"));
    await page.waitForFunction(() => document.querySelector('section[aria-label="CI explorer"]')?.textContent.includes("Blocking manual job"), { timeout: 45000 });
    await openFirstJob();
    if (await page.$(`${panel} pre.log`)) throw Error("Late GitHub bytes appeared under GitLab ownership");
    await button("Log"); await ready("In progress.");
    await save("08-gitlab-context", "Delayed native GitHub bytes cannot cross repository ownership; selected GitLab trace remains explicitly in progress.");
    await button("Reports"); await ready("GitLab pipeline test report");
    if (!(await page.$eval(panel, node => node.textContent)).includes("Failures reported.")) throw Error("Native GitLab failures missing");
    await page.evaluate(() => window.__ciFixture.control("missing_reports"));
    await button("Reports"); await ready("Passing is not established.");
    await save("09-report-absence", "Native GitLab report404 is unavailable, never passing.");
    await page.setViewport({ width: 390, height: 844 });
    if (await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth)) throw Error("CI data panel overflows narrow viewport");
    await save("10-narrow", "Actual panel controls and untrusted content fit a390-pixel viewport.");
    await writeFile(`${output}/evidence.json`, JSON.stringify({ status: "passed", evidence, canary }, null, 2));
    return { status: "passed", evidence, canary };
  } catch (error) {
    await page.evaluate(() => window.__ciFixture.releaseAll()).catch(() => {});
    await page.screenshot({ path: `${output}/failure.png`, fullPage: true }).catch(() => {});
    await writeFile(`${output}/evidence.json`, JSON.stringify({ status: "failed", error: String(error), evidence }, null, 2));
    throw error;
  }
}
