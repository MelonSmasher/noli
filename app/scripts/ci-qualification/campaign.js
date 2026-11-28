// Run only in the parent-authorized Chromium window against the real Pool fixture.
export async function runCampaign({ page }, options) {
  const { mkdir, writeFile, readFile } = await import("node:fs/promises");
  const { createHash } = await import("node:crypto");
  const { resolve } = await import("node:path");
  const { fileURLToPath } = await import("node:url");
  const sourceRoot = options.sourceRoot ?? fileURLToPath(new URL("../../../", import.meta.url));
  const sourceFiles = ["crates/noli-server/examples/ci_ui_qualification.rs", "app/scripts/ci-qualification/prepare.ts", "app/scripts/ci-qualification/ipc.js", "app/scripts/ci-qualification/campaign.js", "app/src/lib/components/ForgeApprovalQueue.svelte", "app/src/lib/components/ForgeCiExplorer.svelte", "app/src/lib/components/ForgeCiControls.svelte", "app/src/lib/components/issues/TasksView.svelte", "app/src/lib/store.svelte.ts", "app/src/lib/forge-ci-actions.ts", "packages/presentation/src/forge/forge-approval.ts"];
  const hashes = Object.fromEntries(await Promise.all(sourceFiles.map(async path => [path, createHash("sha256").update(await readFile(resolve(sourceRoot, path))).digest("hex")])));
  const nativeManifest = await page.evaluate(() => window.__ciFixture.control("manifest"));
  hashes.nativeServerBinary = createHash("sha256").update(await readFile(nativeManifest.server_binary)).digest("hex");
  if (options.rendererRoot) {
    for (const path of ["src/routes/ci-qualification/+page.svelte", "src/app.html"]) hashes["generated/" + path] = createHash("sha256").update(await readFile(resolve(options.rendererRoot, path))).digest("hex");
  }
  const limits = ["Generated private Explorer/Queue composition, not ordinary TasksView or packaged WebView", "Controlled TLS and real native Pool/permissions, not live-forge acceptance", "Independent authenticated HTTP caller, not remote Mesh/fleet identity", "No approved provider writes; proposals are denied through actual production UI", "Gate timeout is fatal; no prepare replay"];
  const report = (status, extra = {}) => ({ status, hashes, limits, evidence, ...extra });
  await mkdir(options.output, { recursive: false, mode: 0o700 });
  const evidence = [];
  const unqualifiedCases = [];
  const explorer = 'section[aria-label="CI explorer"]';
  async function button(label) {
    for (const candidate of await page.$$("main button")) {
      if ((await candidate.evaluate(element => element.textContent.trim())) === label) { await candidate.click(); return; }
    }
    throw Error("Missing actual CI control: " + label);
  }
  async function capture(id, assertions, status = "passed") {
    const screenshot = `${options.output}/${id}.png`;
    await page.screenshot({ path: screenshot, fullPage: true });
    evidence.push({ id, status, assertions, screenshot, ipc: await page.evaluate(() => window.__ciFixture.records()), observation: await observe(), focus: await focus(), native: await control("delivery_receipts") });
    await writeFile(`${options.output}/evidence.json`, JSON.stringify(report("running"), null, 2));
  }
  async function ready(text) {
    await page.waitForFunction(text => {
      const element = document.querySelector('section[aria-label="CI explorer"]');
      return element?.getAttribute("aria-busy") === "false" && element.textContent.includes(text) && !element.querySelector('[role="alert"]');
    }, { timeout: 45000 }, text);
  }
  const queue = ".approval-queue";
  const control = (action, args = {}) => page.evaluate((action, args) => window.__ciFixture.control(action, args), action, args);
  const observe = () => page.evaluate(() => window.__ciFixture.observe());
  const focus = () => page.evaluate(() => window.__ciFixture.focusObservation());
  const prepares = () => page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.approvals" && record.op === "prepare"));
  async function gateHeld(id) {
    await page.waitForFunction(async id => {
      const status = await window.__ciFixture.control("delivery_status", { id });
      if (["expired", "cancelled", "released"].includes(status.phase)) throw Error("Gate ended before hold: " + id);
      return status.phase === "held";
    }, { timeout: 25000, polling: 100 }, id);
    return control("delivery_status", { id });
  }
  async function arm(group, kinds, timeoutMs = 30000) {
    const state = await observe();
    const stream = await page.evaluate(machineId => window.__ciFixture.streams().filter(value => value.machineId === machineId && value.stream === "server"), state.context.machineId);
    if (stream.length !== 1 || !state.connected || !state.sourceRevision || state.subject.kind !== "repository_human") throw Error("Missing unique actual native server source/subject");
    for (const kind of kinds) await control("delivery_arm", { id: group + ":" + kind, group, kind, machineId: state.context.machineId, subject: state.subject, streamId: stream[0].streamId, sourceRevision: state.sourceRevision, timeoutMs });
    return state;
  }
  async function neutralFocus() {
    await page.focus('select[aria-label="Qualification repository"]');
    return focus();
  }
  async function unchangedFocus(before) {
    const after = await focus();
    if (JSON.stringify(after) !== JSON.stringify(before)) throw Error("Unexpected focus, scroll or navigation change: " + JSON.stringify({ before, after }));
    return after;
  }
  async function settleDom() {
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  }
  async function canonical(operationId) {
    await page.waitForFunction(operationId => window.__ciFixture.observe().inputs.some(input => input.body.kind === "input" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.operation_id === operationId), { timeout: 25000 }, operationId);
    await settleDom();
  }
  async function revealed(operationId, expectedHead = operationId) {
    await page.waitForFunction(operationId => window.__ciFixture.observe().reveals.some(value => value.operationId === operationId && value.settled && value.revealed === true), { timeout: 25000 }, operationId);
    if ((await observe()).preparedCallbacks.filter(value => value.operationId === operationId).length !== 1) throw Error("Current operation did not invoke onprepared exactly once");
    const actual = await focus();
    if (!actual.active.inQueue || actual.active.operationId !== expectedHead) throw Error("Local reveal did not focus the canonical FIFO dock: " + JSON.stringify(actual));
    const state = await observe();
    const live = state.inputs.filter(input => input.body.kind === "input" && input.body.state === "live" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.actor.account === state.actingAccount).sort((a, b) => a.created_ms - b.created_ms);
    if (live[0]?.body.prompt.approval.operation.identity.operation_id !== expectedHead) throw Error("Focused operation is not the actual oldest native input");
  }
  async function noLocalReveal(operationId, before, priorCallbackExpected = false) {
    await settleDom();
    const state = await observe();
    const callbacks = state.preparedCallbacks.filter(value => value.operationId === operationId);
    if (callbacks.length !== (priorCallbackExpected ? 1 : 0)) throw Error("Unexpected actual onprepared invocation count for obsolete/nonlocal operation");
    if (state.reveals.some(value => value.operationId === operationId && value.revealed === true)) throw Error("Obsolete/nonlocal operation revealed");
    if ((await page.$eval(explorer, element => element.textContent)).includes(operationId)) throw Error("Obsolete operation feedback survived in Explorer");
    await unchangedFocus(before);
  }
  async function actionReady() {
    // A genuine refresh resets the previous Controls operation; Queue stays mounted.
    await button("Refresh"); await ready("Latest observed attempt 2");
    const toggle = `${explorer} .ci-run-head .ci-controls > button`;
    await page.click(toggle);
    await page.waitForFunction(() => {
      const body = document.querySelector('section[aria-label="CI explorer"] .ci-run-head .ci-action-body');
      return body?.getAttribute("aria-busy") === "false" && !body.querySelector('[role="alert"]') && Array.from(body.querySelectorAll(".ci-action")).some(element => element.querySelector("span")?.textContent === "Retry run" && !element.querySelector("button")?.disabled);
    }, { timeout: 25000 });
  }
  async function prepareOnce() {
    const before = (await prepares()).length;
    const candidates = await page.$$(`${explorer} .ci-run-head .ci-action`);
    for (const candidate of candidates) {
      if (await candidate.evaluate(element => element.querySelector("span")?.textContent === "Retry run")) {
        const actual = await candidate.$("button");
        if (!actual || await actual.evaluate(element => element.disabled)) throw Error("Actual Prepare is unavailable");
        await actual.click();
        await page.waitForFunction(before => window.__ciFixture.records().filter(record => record.action === "forge.approvals" && record.op === "prepare").length > before, { timeout: 25000 }, before);
        const values = await prepares();
        if (values.length !== before + 1) throw Error("Prepare was invoked more than once");
        return values[before];
      }
    }
    throw Error("Missing real Retry run Prepare control");
  }
  async function prepareReply(record) {
    await page.waitForFunction(id => window.__ciFixture.records().some(value => value.id === id && value.delivered), { timeout: 25000 }, record.id);
    const actual = (await prepares()).find(value => value.id === record.id);
    if (!actual.operationId || actual.error || actual.approvalState !== "pending") throw Error("Native prepare did not return a pending approval");
    return actual;
  }
  async function denyPending() {
    for (let count = 0; count < 16; count++) {
      const state = await observe();
      const pending = state.inputs.filter(input => input.body.kind === "input" && input.body.state === "live" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.actor.account === state.actingAccount);
      if (!pending.length) return;
      const dock = await page.$(`${queue} [data-forge-operation]`);
      if (!dock) throw Error("Native pending proposal has no actual dock for genuine denial");
      const operationId = await dock.evaluate(element => element.getAttribute("data-forge-operation"));
      const buttons = await dock.$$("button");
      const deny = [];
      for (const candidate of buttons) if (await candidate.evaluate(element => element.textContent.trim() === "Deny" && !element.disabled)) deny.push(candidate);
      if (deny.length !== 1) throw Error("Actual pending proposal cannot be denied: " + operationId);
      await deny[0].click();
      await page.waitForFunction(operationId => !window.__ciFixture.observe().inputs.some(input => input.body.kind === "input" && input.body.state === "live" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.operation_id === operationId), { timeout: 25000 }, operationId);
      await page.waitForFunction(operationId => window.__ciFixture.records().some(value => value.action === "forge.approvals" && value.op === "decide" && value.operationId === operationId && value.approvalState === "denied" && value.delivered && !value.error), { timeout: 25000 }, operationId);
      const decisions = await page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.approvals" && record.op === "decide"));
      if (!decisions.some(value => value.operationId === operationId && value.approvalState === "denied" && value.delivered && !value.error)) throw Error("Genuine native denial receipt missing");
    }
    throw Error("Pending FIFO cleanup exceeded bounded proposal count");
  }
  async function positive(group, fifoHead) {
    await actionReady();
    const state = await arm(group, ["prepare_reply", "server_batch"]);
    const record = await prepareOnce();
    const before = await neutralFocus();
    const reply = await gateHeld(group + ":prepare_reply");
    const batch = await gateHeld(group + ":server_batch");
    if (!reply.operationId || !batch.operationId || reply.operationId !== batch.operationId || !reply.correlated || !batch.correlated) throw Error("Actual reply/batch operation correlation missing");
    if (fifoHead && (fifoHead === reply.operationId || !reply.baselineOperationIds.includes(fifoHead) || !batch.baselineOperationIds.includes(fifoHead))) throw Error("FIFO predecessor was not genuine canonical membership before this Prepare");
    if (group.startsWith("publication")) {
      await control("delivery_release", { id: group + ":server_batch" });
      await canonical(reply.operationId);
      await unchangedFocus(before);
      if ((await observe()).reveals.some(value => value.operationId === reply.operationId)) throw Error("Publication alone created local reveal intent");
      await control("delivery_release", { id: group + ":prepare_reply" });
    } else {
      await control("delivery_release", { id: group + ":prepare_reply" });
      await prepareReply(record); await settleDom();
      if ((await observe()).inputs.some(input => input.body.kind === "input" && input.body.prompt.kind === "forge_approval" && input.body.prompt.approval.operation.identity.operation_id === reply.operationId)) throw Error("Held batch leaked canonical membership");
      await unchangedFocus(before);
      await control("delivery_release", { id: group + ":server_batch" });
      await canonical(reply.operationId);
    }
    const actual = await prepareReply(record);
    await revealed(actual.operationId, fifoHead ?? actual.operationId);
    const after = await observe();
    if (JSON.stringify(state.identities) !== JSON.stringify(after.identities) || state.sourceRevision !== after.sourceRevision) throw Error("Positive ordering case replaced authority instead of journal-only publication");
    await capture(group, { operationId: actual.operationId, fifoHead: fifoHead ?? actual.operationId, reply, batch, canonicalAfter: after.approvalRevision, currentLocalFocus: true });
    return actual;
  }
  const permissionMessage = "The native repository did not confirm CI write access for this account.";
  const repositoryMissingMessage = "Forge returned HTTP 404.";
  const permissionFailure = { class: "auth", code: "forge_permission_denied", message: permissionMessage };
  const repositoryMissingFailure = { class: "input", code: "forge_not_found", message: repositoryMissingMessage };
  async function actionObservation() {
    return page.$eval(`${explorer} .ci-run-head .ci-controls`, element => {
      const body = element.querySelector(".ci-action-body");
      return {
        busy: body?.getAttribute("aria-busy") === "true",
        alerts: Array.from(element.querySelectorAll('[role="alert"]'), value => value.textContent.trim()),
        operations: Array.from(element.querySelectorAll(".ci-operation"), value => value.textContent.trim()),
        buttons: Array.from(element.querySelectorAll("button"), value => ({ text: value.textContent.trim(), disabled: value.disabled })),
      };
    });
  }
  function actualGateOutcome(gate, outcome, expectedError = permissionFailure) {
    if (gate.nativeOutcome !== outcome) throw Error("Held reply is not an actual native " + outcome);
    if (outcome === "error" && (gate.error?.class !== expectedError.class || gate.error?.code !== expectedError.code || gate.operationId !== null || gate.correlated)) throw Error("Held reply is not the expected genuine native pre-admission error");
    if (outcome === "success" && (!gate.operationId || gate.error !== null)) throw Error("Held reply has no genuine successful operation");
  }
  async function nativeReply(record, outcome, expectedError = permissionFailure) {
    if (outcome === "success") return prepareReply(record);
    await page.waitForFunction(id => window.__ciFixture.records().some(value => value.id === id && value.delivered), { timeout: 25000 }, record.id);
    const actual = (await prepares()).find(value => value.id === record.id);
    if (actual.outcome !== "error" || actual.errorClass !== expectedError.class || actual.error !== expectedError.code || actual.errorMessage !== expectedError.message || actual.operationId) throw Error("Actual delivered Prepare does not retain the expected genuine native error provenance/message");
    return actual;
  }
  async function currentError(record, callbackCount) {
    const actual = await nativeReply(record, "error", repositoryMissingFailure);
    await page.waitForFunction(message => {
      const body = document.querySelector('section[aria-label="CI explorer"] .ci-run-head .ci-action-body');
      return body?.getAttribute("aria-busy") === "false" && body.querySelector('[role="alert"]')?.textContent.includes(message);
    }, { timeout: 25000 }, repositoryMissingMessage);
    const current = await actionObservation();
    if (permissionMessage === repositoryMissingMessage || current.busy || current.alerts.length !== 1 || current.alerts[0] !== actual.errorMessage || current.alerts[0].includes(permissionMessage) || current.operations.length || !current.buttons.some(value => value.text === "Request approval" && !value.disabled)) throw Error("Current genuine distinct native error did not leave usable, idle Controls with its exact real feedback");
    if ((await observe()).preparedCallbacks.length !== callbackCount) throw Error("Failed current Prepare invoked onprepared");
    return { actual, current };
  }
  async function stalePair(group, replacement, oldOutcome, successorMode) {
    await denyPending(); await actionReady();
    const original = await arm(group, ["prepare_reply"], 60000);
    const originalCallbackCount = original.preparedCallbacks.length;
    if (oldOutcome === "error") await control("ci_write_permission", { allowed: false });
    const record = await prepareOnce();
    const reply = await gateHeld(group + ":prepare_reply");
    actualGateOutcome(reply, oldOutcome);
    if (oldOutcome === "error") await control("ci_write_permission", { allowed: true });
    else await canonical(reply.operationId);
    let producer;
    if (replacement === "account") {
      producer = await control("bind_other");
      if (!producer.account_list_unchanged) throw Error("Account replacement changed account list");
      await page.waitForFunction(revision => window.__ciFixture.observe().sourceRevision !== revision, { timeout: 25000 }, original.sourceRevision);
      await control("bind_original");
      await ready("Latest observed attempt 2");
    } else if (replacement === "source") {
      producer = await control("publish_full");
      await page.waitForFunction(revision => window.__ciFixture.observe().sourceRevision === revision, { timeout: 25000 }, producer.sourceRevision);
      await ready("Latest observed attempt 2");
    } else {
      await button("Unmount CI");
      if (await page.$(queue) || await page.$(explorer)) throw Error("Unmount retained production components");
      await button("Mount CI"); await ready("Latest observed attempt 2");
    }
    if ((await observe()).preparedCallbacks.length !== originalCallbackCount) throw Error("Source replacement/remount invoked an obsolete onprepared before reply release");
    // The earlier success is a real canonical pending proposal. Deny it through Queue before the successor.
    await denyPending(); await actionReady();
    const successorGroup = group + "-next";
    const currentSource = await arm(successorGroup, ["prepare_reply"], 60000);
    if (replacement !== "unmount" && currentSource.sourceRevision === original.sourceRevision) throw Error("Replacement did not change the actual source before successor");
    const successorOutcome = successorMode === "busy-success" ? "success" : "error";
    if (successorOutcome === "error") await control("ci_repository_missing", { missing: true });
    const successorRecord = await prepareOnce();
    const successorGate = await gateHeld(successorGroup + ":prepare_reply");
    actualGateOutcome(successorGate, successorOutcome, repositoryMissingFailure);
    if (successorOutcome === "error") await control("ci_repository_missing", { missing: false });
    else await canonical(successorGate.operationId);
    const callbackCount = (await observe()).preparedCallbacks.length;
    if (callbackCount !== originalCallbackCount) throw Error("Held predecessor or successor prematurely invoked onprepared");
    let currentResult;
    if (successorMode === "settled-error") {
      await control("delivery_release", { id: successorGroup + ":prepare_reply" });
      currentResult = await currentError(successorRecord, callbackCount);
    }
    const bodyBefore = await actionObservation();
    if (successorMode === "busy-success" && (!bodyBefore.busy || bodyBefore.alerts.length || bodyBefore.operations.length || bodyBefore.buttons.some(value => value.text === "Request approval" && !value.disabled))) throw Error("Real held successor did not remain busy without stale feedback");
    const before = await neutralFocus();
    await control("delivery_release", { id: group + ":prepare_reply" });
    const staleResult = await nativeReply(record, oldOutcome);
    if (oldOutcome === "error" && successorMode === "settled-error" && (staleResult.errorClass === currentResult.actual.errorClass || staleResult.error === currentResult.actual.error || staleResult.errorMessage === currentResult.actual.errorMessage)) throw Error("Stale/current native error provenance or message is indistinguishable");
    await settleDom();
    const bodyAfter = await actionObservation();
    if (JSON.stringify(bodyAfter) !== JSON.stringify(bodyBefore)) throw Error("Stale success/error/catch/finally changed current successor busy/error/operation/buttons");
    if ((await observe()).preparedCallbacks.length !== callbackCount) throw Error("Obsolete native completion invoked onprepared, even if Queue declined reveal");
    if (reply.operationId && (await observe()).preparedCallbacks.some(value => value.operationId === reply.operationId)) throw Error("Obsolete native success callback survived source ownership replacement");
    await unchangedFocus(before);
    if (successorMode === "busy-success") {
      await control("delivery_release", { id: successorGroup + ":prepare_reply" });
      currentResult = await prepareReply(successorRecord);
      await revealed(currentResult.operationId);
      const current = await actionObservation();
      if (current.busy || current.alerts.length || !current.operations.some(value => value.includes(currentResult.operationId))) throw Error("Current successor success did not complete with genuine feedback");
      if ((await observe()).preparedCallbacks.length !== callbackCount + 1) throw Error("Current successor success callback count is not exactly one");
    }
    await capture(group, { replacement, oldOutcome, successorMode, original, currentSource, producer: producer ?? null, reply, successorGate, staleResult, currentResult, bodyBefore, bodyAfter, obsoleteCallbacks: 0, currentBusyErrorAndFinallyOwned: true });
    await denyPending();
    if (successorMode === "settled-error") { await positive(group + "-positive"); await denyPending(); }
  }
  async function stale(group, replacement) {
    for (const outcome of ["success", "error"]) {
      for (const mode of ["busy-success", "settled-error"]) await stalePair(group + "-" + outcome + "-" + mode, replacement, outcome, mode);
    }
  }
  async function coalesced(group, requireFull) {
    await denyPending(); await actionReady();
    const original = await arm(group, ["before_pull", "server_batch"]);
    await gateHeld(group + ":before_pull");
    const beforePending = (await control("delivery_receipts")).pending;
    const producer = await control("publish_full");
    if (!producer.changed || producer.beforeSourceRevision !== original.sourceRevision || producer.sourceRevision === original.sourceRevision) throw Error("Full producer did not replace the genuine selected source");
    // Same-stream folding may leave pendingEnvelopes unchanged. Statistics cannot gate an attempt.
    const afterProducerPending = (await control("delivery_receipts")).pending;
    const record = await prepareOnce();
    const actual = await prepareReply(record);
    const before = await neutralFocus();
    await settleDom();
    if ((await observe()).sourceRevision !== original.sourceRevision) throw Error("Pre-pull hold leaked replacement into renderer");
    await unchangedFocus(before);
    await control("delivery_release", { id: group + ":before_pull" });
    const batch = await gateHeld(group + ":server_batch");
    if (!batch.correlated || batch.operationId !== actual.operationId) throw Error("Coalesced native batch lacks genuine Prepare correlation");
    const receipts = await control("delivery_receipts");
    const candidates = batch.frames.filter(frame => frame.operationIds.includes(actual.operationId) && frame.sourceRevision === producer.sourceRevision);
    const membership = candidates.find(frame => frame.publication === "forge_approvals") ?? candidates[0];
    if (!membership) throw Error("Actual changed-source canonical membership absent from held batch");
    const frames = receipts.frames.filter(frame => frame.phase === "pulled" && frame.machineId === original.context.machineId && frame.streamId === membership.streamId && frame.sourceRevision === producer.sourceRevision);
    const full = frames.find(frame => frame.publication === "full");
    const grouped = membership.publication === "forge_approvals" && !!full && full.seq === membership.seq && (full.envelopeIndex < membership.envelopeIndex || full.envelopeIndex === membership.envelopeIndex && full.itemIndex < membership.itemIndex);
    const skipped = membership.publication === "forge_approvals" && !full;
    const qualified = requireFull ? grouped : skipped;
    const qualification = qualified ? null : requireFull ? "Actual scheduler did not deliver Full-before-Approval in one Pool batch" : "Actual scheduler did not skip Full before changed-source Approval";
    if (!qualified) unqualifiedCases.push({ id: group, reason: qualification });
    if (membership.sourceRevision !== producer.sourceRevision) throw Error("Actual approval lost the real changed source revision");
    await control("delivery_release", { id: group + ":server_batch" });
    await canonical(actual.operationId);
    await page.waitForFunction(operationId => window.__ciFixture.observe().reveals.some(value => value.operationId === operationId && value.settled && value.revealed === false), { timeout: 25000 }, actual.operationId);
    const after = await observe();
    if (after.sourceRevision !== producer.sourceRevision || after.identities.info === original.identities.info || after.identities.forges === original.identities.forges) throw Error("Changed-source approval did not replace real authority");
    await noLocalReveal(actual.operationId, before, true);
    const delivered = await page.evaluate(seq => window.__ciFixture.records().find(record => record.command === "client_next" && record.delivered && record.batch?.seq === seq)?.batch, membership.seq);
    if (!delivered || !delivered.frames.some(frame => frame.sourceRevision === producer.sourceRevision && frame.operationIds.includes(actual.operationId))) throw Error("Native batch receipt has no actual renderer delivery");
    await capture(group, { operationId: actual.operationId, producer, original, after, beforePending, afterProducerPending, batch, actualBatch: delivered, requestedCase: requireFull ? "full-before-approval" : "watch-skipped-full", qualification, observedPoolGroupedFullBeforeApproval: grouped, observedWatchSkippedFull: skipped, oldIntentRevokedByActualSourceReplacement: true }, qualified ? "passed" : "unqualified");
    await denyPending();
    await positive(group + "-current-control"); await denyPending();
  }
  try {
    await ready("Latest observed attempt 2");
    const isolated = await page.$eval(explorer, element => {
      const external = element.querySelector('section[aria-label="External status checks"]');
      return external?.textContent.includes("External security") && external.textContent.includes("Required")
        && !external.textContent.includes("Test <untrusted>") && !element.querySelector("untrusted");
    });
    if (!isolated) throw Error("External required statuses are not separate from escaped CI jobs");
    await capture("01-github-current", "Native attempt 2 is latest observed; external required security status is separate from jobs.");
    const references = await page.$eval(`${explorer} section[aria-label="Reusable workflows"]`, element => element.textContent);
    if (!references.includes("reusable.yml@main") || !references.includes("refs/heads/main")) throw Error("Native reusable workflow source identity is missing");
    const actorBefore = await page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.ci").length);
    await page.evaluate(() => window.__ciFixture.hold("forge.ci")); await button("Refresh");
    await page.waitForFunction(before => window.__ciFixture.records().filter(record => record.action === "forge.ci").slice(before).some(record => record.completed && !record.delivered), { timeout: 45000 }, actorBefore);
    const binding = await page.evaluate(() => window.__ciFixture.control("bind_other"));
    if (!binding.account_list_unchanged) throw Error("Binding regression changed the account list instead of only the acting binding");
    await page.waitForFunction(before => window.__ciFixture.records().filter(record => record.action === "forge.ci").length > before + 1, { timeout: 45000 }, actorBefore);
    await page.evaluate(() => window.__ciFixture.release("forge.ci"));
    await page.waitForFunction(() => {
      const element = document.querySelector('section[aria-label="CI explorer"]');
      return element?.getAttribute("aria-busy") === "false" && element.querySelector('[role="alert"]') && !element.textContent.includes("Build and deploy");
    }, { timeout: 45000 });
    await capture("01b-binding-switch", "Changing the acting binding without changing the serialized account list clears the real delayed native result and rejects the stale expected owner.");
    await page.evaluate(() => window.__ciFixture.control("bind_original"));
    await ready("Latest observed attempt 2");
    await page.click(`${explorer} input[type="number"]`, { clickCount: 3 });
    await page.keyboard.press("Backspace"); await page.type(`${explorer} input[type="number"]`, "1"); await page.keyboard.press("Enter");
    await ready("Historical attempt 1. Latest observed: 2.");
    const older = await page.$eval(explorer, element => element.textContent);
    if (!older.includes("cancelled") || older.includes("Latest observed attempt 1")) throw Error("Historical cancelled attempt labelled current");
    await capture("02-github-historical", "Keyboard attempt selection shows native cancelled attempt 1, never labels it current.");
    await button("Cached"); await ready("Cached, not current");
    if (!(await page.$eval(explorer, element => element.textContent)).includes("Historical attempt 1")) throw Error("Cache lost historical attempt partition");
    await capture("03-historical-cache", "Offline native cache retains selected historical attempt and stale label.");
    const before = await page.evaluate(() => window.__ciFixture.records().filter(record => record.action === "forge.ci").length);
    await page.evaluate(() => window.__ciFixture.hold("forge.ci")); await button("Refresh");
    await page.waitForFunction(before => window.__ciFixture.records().filter(record => record.action === "forge.ci").slice(before).some(record => record.completed && !record.delivered), { timeout: 45000 }, before);
    await page.select('select[aria-label="Qualification repository"]', "1");
    await page.evaluate(() => window.__ciFixture.release("forge.ci"));
    await ready("Blocking manual job");
    if ((await page.$eval(explorer, element => element.textContent)).includes("Build and deploy")) throw Error("Late GitHub result replaced selected GitLab repository");
    await capture("04-owner-switch", "A held real native GitHub result cannot overwrite the selected GitLab owner.");
    await page.click(`${explorer} input[type="checkbox"]`); await ready("Retried, historical");
    const gitlab = await page.$eval(explorer, element => element.textContent);
    for (const expected of ["Blocking manual job", "Allowed failure", "canceled", "Retried, historical", "Downstream pipelines", "blocked", "Separate repository authorization required", "Provider did not report downstream repository identity", "Compliance approval"]) {
      if (!gitlab.includes(expected)) throw Error("Missing GitLab distinction: " + expected);
    }
    const required = await page.$eval(`${explorer} section[aria-label="External status checks"]`, element => element.textContent);
    if (!required.includes("Compliance approval") || !required.includes("Required")) throw Error("GitLab external required status is not separate");
    await capture("05-gitlab-retries-children", "Retried, blocking manual, allowed failure, cancelled and child/downstream references render from native responses.");
    await page.setViewport({ width: 390, height: 844 });
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth > window.innerWidth);
    if (overflow) throw Error("CI explorer overflows narrow viewport");
    await capture("06-narrow", "Actual component remains usable at a 390-pixel viewport.");
    await page.setViewport({ width: 1100, height: 900 });
    await button("Unmount CI");
    if (await page.$(explorer)) throw Error("Explorer remained mounted");
    await button("Mount CI"); await ready("Blocking manual job");
    await capture("07-remount", "Remount uses current repository ownership and native defaults, not previous historical UI state.");
    await page.select('select[aria-label="Qualification repository"]', "0");
    await ready("Historical attempt 1"); await button("Latest attempt"); await ready("Latest observed attempt 2");
    await control("enable_actions");
    const effectsBefore = await control("action_counts");
    await denyPending();
    const local = await positive("publication-first"); await denyPending();
    await positive("reply-first"); await denyPending();
    await actionReady();
    const predecessorRecord = await prepareOnce();
    const predecessor = await prepareReply(predecessorRecord);
    await canonical(predecessor.operationId); await revealed(predecessor.operationId);
    await positive("fifo-earlier-predecessor", predecessor.operationId);
    await denyPending();
    await actionReady();
    const nonlocalBefore = await neutralFocus();
    const callbackCount = (await observe()).preparedCallbacks.length;
    const remote = await page.evaluate(proposal => window.__ciFixture.controllerPrepare(proposal), local.proposal);
    if (remote.command !== "forge.approvals" || remote.result?.op !== "approval" || remote.result.data.approval.state !== "pending") throw Error("Independent authenticated controller lacks real pending Prepare receipt");
    const remoteId = remote.result.data.operation.identity.operation_id;
    await canonical(remoteId); await unchangedFocus(nonlocalBefore);
    if ((await observe()).preparedCallbacks.length !== callbackCount || (await observe()).preparedCallbacks.some(value => value.operationId === remoteId)) throw Error("Independent authenticated caller invoked local onprepared");
    await capture("nonlocal-no-focus", { operationId: remoteId, actualNativeOwner: remote.result.data.approval.binding.owner, canonicalMembership: true, noLocalCallbackFocusScrollOrNavigation: true });
    await denyPending();
    await positive("nonlocal-current-control"); await denyPending();
    await stale("held-account-replacement", "account");
    await stale("held-source-replacement", "source");
    await stale("held-unmount", "unmount");
    await coalesced("pre-pull-full-before-approval", true);
    await coalesced("pre-pull-watch-skipped-full", false);
    const effectsAfter = await control("action_counts");
    if (JSON.stringify(effectsBefore) !== JSON.stringify(effectsAfter) || effectsAfter.some(value => value.effects !== 0)) throw Error("Qualification dispatched provider writes");
    await control("delivery_release_all");
    await control("ci_write_permission", { allowed: true });
    await control("ci_repository_missing", { missing: false });
    const finalNative = await control("delivery_receipts");
    if (finalNative.gates.some(gate => ["armed", "held", "expired", "cancelled"].includes(gate.phase))) throw Error("Native gates did not finish by genuine release");
    const status = unqualifiedCases.length ? "unqualified" : "passed";
    await writeFile(`${options.output}/evidence.json`, JSON.stringify(report(status, { effectsBefore, effectsAfter, finalNative, unqualifiedCases }), null, 2));
    return report(status, { effectsBefore, effectsAfter, finalNative, unqualifiedCases });
  } catch (error) {
    const cleanup = { rendererHoldsReleased: false, nativeHoldsReleased: false, permissionFaultRestored: false, repositoryFaultRestored: false, pendingProposalsDenied: false };
    try { await page.evaluate(() => window.__ciFixture.releaseAll()); cleanup.rendererHoldsReleased = true; } catch (releaseError) { cleanup.rendererError = String(releaseError); }
    try { await control("delivery_release_all"); cleanup.nativeHoldsReleased = true; } catch (releaseError) { cleanup.nativeError = String(releaseError); }
    try { await control("ci_write_permission", { allowed: true }); cleanup.permissionFaultRestored = true; } catch (restoreError) { cleanup.permissionError = String(restoreError); }
    try { await control("ci_repository_missing", { missing: false }); cleanup.repositoryFaultRestored = true; } catch (restoreError) { cleanup.repositoryError = String(restoreError); }
    try {
      const state = await observe();
      if (!state.mounted) await button("Mount CI");
      if (state.selected !== 0) await page.select('select[aria-label="Qualification repository"]', "0");
      await control("bind_original");
      await ready("Latest observed attempt 2");
      await denyPending(); cleanup.pendingProposalsDenied = true;
    } catch (denyError) { cleanup.denialError = String(denyError); }
    let native;
    try { native = await control("delivery_receipts"); } catch (receiptError) { cleanup.receiptError = String(receiptError); }
    await page.screenshot({ path: `${options.output}/failure.png`, fullPage: true }).catch(() => {});
    await writeFile(`${options.output}/evidence.json`, JSON.stringify(report(error.qualification ?? "failed", { error: String(error), cleanup, native }), null, 2));
    throw error;
  }
}
