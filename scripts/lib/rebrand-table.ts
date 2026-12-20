/**
 * The one mapping table behind `scripts/rebrand.ts`: what an upstream T3 Code tree loses, which
 * files keep upstream's text, and how every T3 name, path, host and identifier becomes Noli's.
 * The same input tree always gives the same output tree, so each upstream stable release can be
 * renamed before it is merged and the rename never conflicts with itself.
 */

/**
 * Paths removed from every renamed tree: everything the fork deleted from upstream (Connect, relay
 * and hosted infrastructure, SSH, Tailscale, telemetry, feedback, guest links, update checks, T3
 * account sign-in, the removed agent harnesses, the mobile apps, the marketing and docs sites, T3's
 * project process files, and the tests of all of these). A trailing `/` removes a directory.
 */
export const REMOVED_PATHS: ReadonlyArray<string> = [
  ".agents/skills/contribution-triage/",
  ".agents/skills/launch-video/",
  ".agents/skills/test-t3-mobile/",
  ".coderabbit.config.ts",
  ".env.example",
  ".github/ISSUE_TEMPLATE/",
  ".github/SECURITY.md",
  ".github/TRIAGE_EXEMPTIONS.td",
  ".github/VOUCHED.td",
  ".github/actions/drop-checkout-credentials/",
  ".github/actions/eas-local-build/",
  ".github/actions/record-build-tag/",
  ".github/actions/setup-apt-mirrors/",
  ".github/actions/setup-ci-deps/",
  ".github/pull_request_template.md",
  ".github/readme/",
  ".github/scripts/asc-next-build-number.mjs",
  ".github/scripts/asc-next-build-number.test.mjs",
  ".github/scripts/check-nightly-release.cjs",
  ".github/scripts/check-nightly-release.test.cjs",
  ".github/scripts/mirror-play-apk.cjs",
  ".github/scripts/mobile-ios-preview-record.cjs",
  ".github/scripts/mobile-preview-comment.cjs",
  ".github/scripts/pr-limits.cjs",
  ".github/scripts/relay-state-output.test.cjs",
  ".github/scripts/set-mobile-version.cjs",
  ".github/scripts/set-release-version.cjs",
  ".github/scripts/stage-preview-bundle.py",
  ".github/scripts/stage-preview-bundle.test.py",
  ".github/scripts/test-delta.cjs",
  ".github/scripts/thread-transfer-report.cjs",
  ".github/scripts/thread-transfer-report.test.cjs",
  ".github/scripts/vercel-deployment-output.test.cjs",
  ".github/scripts/workflow-credentials.test.cjs",
  ".github/triage/",
  ".github/workflows/",
  ".task-cache.json",
  "CONTRIBUTING.md",
  "TRADEMARK.md",
  "apps/desktop/src/app/DesktopClerk.test.ts",
  "apps/desktop/src/app/DesktopClerk.ts",
  "apps/desktop/src/app/DesktopLegacyLocalStorage.ts",
  "apps/desktop/src/app/DesktopPreReadyFileSystem.ts",
  "apps/desktop/src/app/chromiumLocalStorage.ts",
  "apps/desktop/src/backend/DesktopNetworkInterfaces.ts",
  "apps/desktop/src/backend/DesktopServerExposure.test.ts",
  "apps/desktop/src/backend/DesktopServerExposure.ts",
  "apps/desktop/src/backend/tailscaleEndpointProvider.test.ts",
  "apps/desktop/src/backend/tailscaleEndpointProvider.ts",
  "apps/desktop/src/electron/ElectronHttpExecutor.test.ts",
  "apps/desktop/src/electron/ElectronUpdater.test.ts",
  "apps/desktop/src/electron/ElectronUpdater.ts",
  "apps/desktop/src/electron/ElectronUpdaterDeb.test.ts",
  "apps/desktop/src/ipc/SshOnboardingClaims.test.ts",
  "apps/desktop/src/ipc/SshOnboardingClaims.ts",
  "apps/desktop/src/ipc/methods/legacyLocalStorage.ts",
  "apps/desktop/src/ipc/methods/localEnvironment.test.ts",
  "apps/desktop/src/ipc/methods/serverExposure.ts",
  "apps/desktop/src/ipc/methods/sshEnvironment.test.ts",
  "apps/desktop/src/ipc/methods/sshEnvironment.ts",
  "apps/desktop/src/ipc/methods/updates.ts",
  "apps/desktop/src/legacyLocalStorageMerge.test.ts",
  "apps/desktop/src/legacyLocalStorageMerge.ts",
  "apps/desktop/src/settings/DesktopSavedEnvironments.test.ts",
  "apps/desktop/src/settings/DesktopSavedEnvironments.ts",
  "apps/desktop/src/ssh/",
  "apps/desktop/src/updates/",
  "apps/docs/",
  "apps/marketing/",
  "apps/mobile-nitro/",
  "apps/mobile/",
  "apps/server/src/auth/EnvironmentAuthAdmin.test.ts",
  "apps/server/src/cli/connect.test.ts",
  "apps/server/src/cli/connect.ts",
  "apps/server/src/cli/connectRequest.ts",
  "apps/server/src/cli/environment.test.ts",
  "apps/server/src/cli/feedback.ts",
  "apps/server/src/cli/install.test.ts",
  "apps/server/src/cli/install.ts",
  "apps/server/src/cli/pair.test.ts",
  "apps/server/src/cli/pair.ts",
  "apps/server/src/cli/service.test.ts",
  "apps/server/src/cli/service.ts",
  "apps/server/src/cli/serviceLauncher.ts",
  "apps/server/src/cli/servicePreflight.ts",
  "apps/server/src/cli/sshHelper.test.ts",
  "apps/server/src/cli/sshHelper.ts",
  "apps/server/src/cli/uninstall.test.ts",
  "apps/server/src/cli/uninstall.ts",
  "apps/server/src/cli/up.connect.test.ts",
  "apps/server/src/cli/up.test.ts",
  "apps/server/src/cli/up.ts",
  "apps/server/src/cli/update.test.ts",
  "apps/server/src/cli/update.ts",
  "apps/server/src/cli/updateProgress.ts",
  "apps/server/src/cloud/",
  "apps/server/src/desktopUpdate/",
  "apps/server/src/device/SshDeviceHost.test.ts",
  "apps/server/src/device/SshDeviceHost.ts",
  "apps/server/src/device/localSshDeviceHost.test.ts",
  "apps/server/src/device/localSshDeviceHost.ts",
  "apps/server/src/device/sshDeviceScript.test.ts",
  "apps/server/src/device/sshDeviceScript.ts",
  "apps/server/src/environment/DirectEndpoints.test.ts",
  "apps/server/src/environment/DirectEndpoints.ts",
  "apps/server/src/environment/RemoteOpenTargets.test.ts",
  "apps/server/src/environment/RemoteOpenTargets.ts",
  "apps/server/src/feedback/",
  "apps/server/src/guest/",
  "apps/server/src/mcp/toolkits/feedback/",
  "apps/server/src/orchestration-v2/GuestShare.test.ts",
  "apps/server/src/peer/PeerClientPairing.test.ts",
  "apps/server/src/peer/PeerClientPairing.ts",
  "apps/server/src/peer/http.ts",
  "apps/server/src/persistence/AuthConnectDevices.ts",
  "apps/server/src/policy/managedLimits.test.ts",
  "apps/server/src/policy/managedUpdates.ts",
  "apps/server/src/provider/ModelManifest.test.ts",
  "apps/server/src/relay/",
  "apps/server/src/scheduledTasks/RelayDeliveryProof.ts",
  "apps/server/src/serviceLauncher.test.ts",
  "apps/server/src/serviceLauncher.ts",
  "apps/server/src/startupAccess.test.ts",
  "apps/server/src/telemetry/",
  "apps/server/src/testUtils/managedServiceEnv.setup.ts",
  "apps/web/public/.well-known/",
  "apps/web/src/cloud/",
  "apps/web/src/components/ConnectDeviceApprovalCoordinator.tsx",
  "apps/web/src/components/GitHubStarPrompt.test.ts",
  "apps/web/src/components/GitHubStarPrompt.tsx",
  "apps/web/src/components/HostedEmptyState.tsx",
  "apps/web/src/components/InstallT3Commands.tsx",
  "apps/web/src/components/ServerUpdateAction.browser.test.tsx",
  "apps/web/src/components/ServerUpdateAction.tsx",
  "apps/web/src/components/auth/ApproveAgentSurface.tsx",
  "apps/web/src/components/auth/PairingRouteSurface.browser.test.tsx",
  "apps/web/src/components/chat/ComposerFeedback.tsx",
  "apps/web/src/components/chat/ComposerServerUpdateStatus.tsx",
  "apps/web/src/components/chat/FeedbackRequestCard.tsx",
  "apps/web/src/components/chat/GuestShareControls.tsx",
  "apps/web/src/components/chat/LinkRequestCard.tsx",
  "apps/web/src/components/chat/guestShareAvailability.ts",
  "apps/web/src/components/chat/guestShareDialogState.ts",
  "apps/web/src/components/chat/useAutoBalanceUpdateBanner.tsx",
  "apps/web/src/components/clerk/",
  "apps/web/src/components/cloud/",
  "apps/web/src/components/desktop/DesktopWebLinkCoordinator.browser.test.tsx",
  "apps/web/src/components/desktop/DesktopWebLinkCoordinator.tsx",
  "apps/web/src/components/desktop/SshPasswordPromptDialog.browser.test.tsx",
  "apps/web/src/components/desktop/SshPasswordPromptDialog.tsx",
  "apps/web/src/components/desktopUpdate.logic.test.ts",
  "apps/web/src/components/desktopUpdate.logic.ts",
  "apps/web/src/components/desktopUpdate.toast.tsx",
  "apps/web/src/components/device/DeviceSetup.test.ts",
  "apps/web/src/components/guest/",
  "apps/web/src/components/mcp/logos/",
  "apps/web/src/components/mcp/mcpApps.ts",
  "apps/web/src/components/mcp/mcpGate.test.ts",
  "apps/web/src/components/mcp/mcpGate.ts",
  "apps/web/src/components/promptLinks/",
  "apps/web/src/components/settings/AddEnvironmentDialog.browser.test.tsx",
  "apps/web/src/components/settings/AddEnvironmentDialog.tsx",
  "apps/web/src/components/settings/AuthorizedClientsSettings.browser.test.tsx",
  "apps/web/src/components/settings/ConnectDeviceApprovalSettings.tsx",
  "apps/web/src/components/settings/ConnectionsSettings.logic.test.ts",
  "apps/web/src/components/settings/DeviceHostEditor.tsx",
  "apps/web/src/components/settings/EnvironmentRoutesList.browser.test.tsx",
  "apps/web/src/components/settings/EnvironmentRoutesList.tsx",
  "apps/web/src/components/settings/EnvironmentsMap.browser.test.tsx",
  "apps/web/src/components/settings/EnvironmentsMap.tsx",
  "apps/web/src/components/settings/EnvironmentsMapDetails.tsx",
  "apps/web/src/components/settings/LinkEnvironmentDialog.browser.test.tsx",
  "apps/web/src/components/settings/LinkMachineSelect.tsx",
  "apps/web/src/components/settings/LinkSeveralEnvironments.tsx",
  "apps/web/src/components/settings/LocalEnvironmentSetting.tsx",
  "apps/web/src/components/settings/MobileAppSettingsRow.tsx",
  "apps/web/src/components/settings/RenameEnvironmentDialog.tsx",
  "apps/web/src/components/settings/RevokeConnectDeviceDialog.tsx",
  "apps/web/src/components/settings/SavedEnvironmentRows.tsx",
  "apps/web/src/components/settings/UpdateTrackSwitchDialog.tsx",
  "apps/web/src/components/settings/deviceHostConnectionChecks.test.ts",
  "apps/web/src/components/settings/deviceHostConnectionChecks.ts",
  "apps/web/src/components/settings/deviceHostsSettings.logic.test.ts",
  "apps/web/src/components/settings/deviceHostsSettings.logic.ts",
  "apps/web/src/components/settings/environmentsMap.logic.test.ts",
  "apps/web/src/components/settings/environmentsMap.logic.ts",
  "apps/web/src/components/settings/pairingUrls.test.ts",
  "apps/web/src/components/settings/pairingUrls.ts",
  "apps/web/src/components/settings/updateTrackSwitch.logic.test.ts",
  "apps/web/src/components/settings/updateTrackSwitch.logic.ts",
  "apps/web/src/components/settings/useHostConnectionChecks.ts",
  "apps/web/src/components/sidebar/DesktopUpdateStatusIcon.tsx",
  "apps/web/src/components/sidebar/SidebarProviderUpdatePill.browser.test.tsx",
  "apps/web/src/components/sidebar/SidebarProviderUpdatePill.tsx",
  "apps/web/src/components/sidebar/SidebarUpdateCapsule.tsx",
  "apps/web/src/components/sidebar/SidebarUpdatePill.browser.test.tsx",
  "apps/web/src/components/sidebar/SidebarUpdatePill.tsx",
  "apps/web/src/components/sidebar/SidebarUpdateReleaseNotes.tsx",
  "apps/web/src/components/sidebar/UpdateEverythingDialog.tsx",
  "apps/web/src/components/sidebar/updateEverything.logic.test.ts",
  "apps/web/src/components/sidebar/updateEverything.logic.ts",
  "apps/web/src/components/sidebar/updateEverythingRun.test.ts",
  "apps/web/src/components/sidebar/updateEverythingRun.tsx",
  "apps/web/src/components/sidebar/useUpdateEverything.ts",
  "apps/web/src/connection/onboarding.ts",
  "apps/web/src/connection/runtime.browser.test.ts",
  "apps/web/src/guestPage.ts",
  "apps/web/src/hostedPairing.test.ts",
  "apps/web/src/hostedPairing.ts",
  "apps/web/src/lib/runtime.test.ts",
  "apps/web/src/localEnvironment.ts",
  "apps/web/src/openVsxThemes.browser.test.ts",
  "apps/web/src/routes/_chat.new.tsx",
  "apps/web/src/routes/approve-agent.tsx",
  "apps/web/src/routes/connect.tsx",
  "apps/web/src/routes/guest.tsx",
  "apps/web/src/state/connectMcpApproval.ts",
  "apps/web/src/state/desktopNetworkAccess.ts",
  "apps/web/src/state/desktopSshHosts.ts",
  "apps/web/src/state/desktopUpdate.ts",
  "apps/web/src/state/linkedThreadView.test.ts",
  "apps/web/src/state/npmRelease.test.ts",
  "apps/web/src/state/npmRelease.ts",
  "apps/web/src/state/relay.ts",
  "apps/web/src/versionSkew.test.ts",
  "apps/web/src/versionSkew.ts",
  "apps/web/vercel.ts",
  "assets/dev/app-icon.icon/Assets/annotations.svg",
  "assets/dev/app-icon.icon/Assets/background.svg",
  "assets/nightly/app-icon.icon/Assets/background.svg",
  "assets/nightly/app-icon.icon/Assets/cloud-lower-left.svg",
  "assets/nightly/app-icon.icon/Assets/cloud-upper-right.svg",
  "docs/internals/06_t3-connect.md",
  "docs/internals/07_server-updates.md",
  "docs/internals/08_product-analytics.md",
  "docs/internals/11_mobile-layout.md",
  "docs/internals/12_mobile-navigation.md",
  "docs/internals/13_mobile-development.md",
  "docs/internals/images/",
  "docs/operations/02_connect-setup.md",
  "docs/operations/03_release.md",
  "docs/operations/05_relay-observability.md",
  "docs/user/",
  "infra/",
  "oxlint-plugin-t3code/rules/no-ambiguous-detail-navigation.test.ts",
  "oxlint-plugin-t3code/rules/no-ambiguous-detail-navigation.ts",
  "oxlint-plugin-t3code/rules/no-mobile-pull-request-glyph-literals.test.ts",
  "oxlint-plugin-t3code/rules/no-mobile-pull-request-glyph-literals.ts",
  "oxlint-plugin-t3code/rules/no-mobile-uniwind-theme-escape-hatches.test.ts",
  "oxlint-plugin-t3code/rules/no-mobile-uniwind-theme-escape-hatches.ts",
  "packages/client-runtime/src/authorization/tokenStore.ts",
  "packages/client-runtime/src/connectDeviceNotices.test.ts",
  "packages/client-runtime/src/connectDeviceNotices.ts",
  "packages/client-runtime/src/connection/diagnosis.test.ts",
  "packages/client-runtime/src/connection/errors.test.ts",
  "packages/client-runtime/src/connection/onboarding.ssh.test.ts",
  "packages/client-runtime/src/connection/onboarding.test.ts",
  "packages/client-runtime/src/connection/onboarding.ts",
  "packages/client-runtime/src/connection/outdatedHostUpdate.test.ts",
  "packages/client-runtime/src/connection/outdatedHostUpdate.ts",
  "packages/client-runtime/src/environment/endpoint.test.ts",
  "packages/client-runtime/src/feedbackRequest.ts",
  "packages/client-runtime/src/relay/",
  "packages/client-runtime/src/state/connectMcpApproval.ts",
  "packages/client-runtime/src/state/guestShare.test.ts",
  "packages/client-runtime/src/state/guestShare.ts",
  "packages/client-runtime/src/state/outdatedServerUpdate.ts",
  "packages/client-runtime/src/state/relayDiscovery.ts",
  "packages/client-runtime/src/state/threadFeedback.test.ts",
  "packages/client-runtime/src/state/threadFeedback.ts",
  "packages/contracts/src/agentFeedback.ts",
  "packages/contracts/src/environment.test.ts",
  "packages/contracts/src/guestShare.test.ts",
  "packages/contracts/src/guestStream.ts",
  "packages/contracts/src/relay.ts",
  "packages/contracts/src/relayClient.ts",
  "packages/contracts/src/relayHostRequests.ts",
  "packages/contracts/src/remoteAccess.ts",
  "packages/shared/src/advertisedEndpoint.test.ts",
  "packages/shared/src/advertisedEndpoint.ts",
  "packages/shared/src/connectAuth.test.ts",
  "packages/shared/src/connectAuth.ts",
  "packages/shared/src/favicon.test.ts",
  "packages/shared/src/hostRequest.test.ts",
  "packages/shared/src/hostRequest.ts",
  "packages/shared/src/mobileSourceMaps.ts",
  "packages/shared/src/relayAuth.test.ts",
  "packages/shared/src/relayAuth.ts",
  "packages/shared/src/relayClient.test.ts",
  "packages/shared/src/relayClient.ts",
  "packages/shared/src/relayJwt.test.ts",
  "packages/shared/src/relayJwt.ts",
  "packages/shared/src/relaySigning.test.ts",
  "packages/shared/src/relaySigning.ts",
  "packages/shared/src/relayTracing.test.ts",
  "packages/shared/src/relayTracing.ts",
  "packages/shared/src/relayUrl.test.ts",
  "packages/shared/src/relayUrl.ts",
  "packages/shared/src/remote.test.ts",
  "packages/shared/src/telemetryId.test.ts",
  "packages/shared/src/telemetryId.ts",
  "packages/ssh/",
  "packages/tailscale/",
  "packaging/",
  "patches/@alchemy.run__test@2.0.0-beta.85.patch",
  "patches/@clerk__expo-native-components@1.0.0.patch",
  "patches/@exodus__bytes@1.15.1.patch",
  "patches/@expo__ui@58.0.29.patch",
  "patches/@react-native-menu__menu@2.0.0.patch",
  "patches/@react-native__normalize-colors@0.88.1.patch",
  "patches/@react-navigation%2Fnative-stack@7.21.0.patch",
  "patches/alchemy@2.0.0-beta.85.patch",
  "patches/electron-updater@6.8.9.patch",
  "patches/expo-audio@58.0.12.patch",
  "patches/expo-modules-core@58.1.0.patch",
  "patches/expo-network@58.0.5.patch",
  "patches/expo-sharing@58.0.23.patch",
  "patches/expo-video@58.0.14.patch",
  "patches/expo-widgets@58.0.29.patch",
  "patches/nitro-ui-cli@0.4.0.patch",
  "patches/nitro-ui-dev@0.4.0.patch",
  "patches/nitro-ui-navigation@0.4.0.patch",
  "patches/nitro-ui-renderer@0.4.0.patch",
  "patches/react-native-gesture-handler@3.5.0.patch",
  "patches/react-native-image-viewing@0.2.2.patch",
  "patches/react-native-keyboard-controller@1.23.0.patch",
  "patches/react-native-pdf-jsi@6.1.0.patch",
  "patches/react-native-reanimated@4.8.0.patch",
  "patches/react-native-svg@15.16.1.patch",
  "patches/react-native-webview@14.0.1.patch",
  "patches/react-native-worklets@0.14.0.patch",
  "scripts/aur-release.test.ts",
  "scripts/build-npm-launcher.test.ts",
  "scripts/build-npm-launcher.ts",
  "scripts/convert-device-model.py",
  "scripts/export-android-icons.ts",
  "scripts/generate-release-notes.ts",
  "scripts/install.ps1",
  "scripts/install.sh",
  "scripts/install.test.ts",
  "scripts/lib/cached-tests.test.ts",
  "scripts/lib/cached-tests.ts",
  "scripts/lib/dev-share.test.ts",
  "scripts/lib/dev-share.ts",
  "scripts/lib/public-config.test.ts",
  "scripts/lib/update-manifest.ts",
  "scripts/merge-release-update-manifests.test.ts",
  "scripts/merge-release-update-manifests.ts",
  "scripts/merge-update-manifests.test.ts",
  "scripts/merge-update-manifests.ts",
  "scripts/metrics/mobile/",
  "scripts/mobile-audit.ts",
  "scripts/mobile-audit/",
  "scripts/mobile-behavior.ts",
  "scripts/mobile-behavior/",
  "scripts/mobile-e2e.ts",
  "scripts/mobile-e2e/",
  "scripts/mobile-native-client.test.ts",
  "scripts/mobile-native-client.ts",
  "scripts/mobile-native-static-check.ts",
  "scripts/mobile-showcase-environment.ts",
  "scripts/mobile-showcase.config.ts",
  "scripts/mobile-showcase.ts",
  "scripts/mock-update-server.ts",
  "scripts/notify-discord-release.test.ts",
  "scripts/notify-discord-release.ts",
  "scripts/npm-launcher/",
  "scripts/release-smoke.ts",
  "scripts/resolve-nightly-release.ts",
  "scripts/resolve-previous-release-tag.test.ts",
  "scripts/resolve-previous-release-tag.ts",
  "scripts/scenarios/auto-machine-keeps-new-base.e2e.ts",
  "scripts/scenarios/auto-machine-uses-destination-workspace.e2e.ts",
  "scripts/scenarios/branch-picker-keeps-offline-refs.e2e.ts",
  "scripts/scenarios/closed-linked-thread-stays-closed-during-pairing.e2e.ts",
  "scripts/scenarios/device-host-test-keeps-pending-status.e2e.ts",
  "scripts/scenarios/dismissed-machine-clone-keeps-new-dialog.e2e.ts",
  "scripts/scenarios/finished-disconnect-keeps-current-thread.e2e.ts",
  "scripts/scenarios/git-menu-branch-keeps-whole-characters.e2e.ts",
  "scripts/scenarios/github-closing-pr-after-first-page.e2e.ts",
  "scripts/scenarios/handoff-picks-project-on-linked-machine.e2e.ts",
  "scripts/scenarios/ignored-file-search-reaches-large-inventory.e2e.ts",
  "scripts/scenarios/issue-link-picker-explains-older-remote-thread.e2e.ts",
  "scripts/scenarios/issues-failed-next-page-waits-for-retry.e2e.ts",
  "scripts/scenarios/issues-retry-keeps-pending-environment.e2e.ts",
  "scripts/scenarios/linked-thread-connects-before-fallback-timeout.e2e.ts",
  "scripts/scenarios/linked-thread-retry-reads-again.e2e.ts",
  "scripts/scenarios/machine-switch-keeps-selected-models.e2e.ts",
  "scripts/scenarios/machine-switch-reads-workspace-default.e2e.ts",
  "scripts/scenarios/mention-finds-older-linked-thread.e2e.ts",
  "scripts/scenarios/mobile-checkout-failure-details-on-open.e2e.ts",
  "scripts/scenarios/mobile-opens-a-seeded-thread.e2e.ts",
  "scripts/scenarios/mobile-usage-cost-follows-app-language.e2e.ts",
  "scripts/scenarios/new-task-draft-title-keeps-whole-characters.e2e.ts",
  "scripts/scenarios/pairing-completion-keeps-reopened-dialog.e2e.ts",
  "scripts/scenarios/pull-requests-keep-failed-continuation.e2e.ts",
  "scripts/scenarios/removed-environment-closes-its-toasts.e2e.ts",
  "scripts/scenarios/removing-environment-clears-permission-notice.e2e.ts",
  "scripts/scenarios/second-server.ts",
  "scripts/scenarios/t3-mobile.ts",
  "scripts/scenarios/terminal-font-size-follows-app-language.e2e.ts",
  "scripts/scenarios/terminal-latched-modifier-reads-selected.e2e.ts",
  "scripts/test-cached.ts",
  "scripts/update-release-package-versions.test.ts",
  "scripts/update-release-package-versions.ts",
];

/**
 * Files that keep upstream's text: licences carry T3 Tools' copyright notice, which the MIT
 * licence requires in every copy; vendored references and the fork's own tooling are not product.
 */
export const KEPT_PATHS: ReadonlyArray<RegExp> = [
  /(^|\/)LICENSE[^/]*$/,
  /(^|\/)NOTICE[^/]*$/,
  /^third-party-licenses\//,
  // Third-party diffs and vendored tarballs: pnpm pins both by hash.
  /^patches\//,
  /^apps\/[^/]+\/deps\/[^/]+\.tgz$/,
  /^\.repos\//,
  /^\.noli-prototype\//,
  // The fork's own tools for upstream: they name upstream on purpose.
  /^scripts\/(?:rebrand(?:\.test)?|check-identity|upstream-sync|upstream-report)\.ts$/,
  /^scripts\/lib\/upstream(?:\.test)?\.ts$/,
  /^scripts\/lib\/licence-attribution\.test\.ts$/,
  /^scripts\/lib\/rebrand-table\.ts$/,
];

/**
 * Rewritten files the rename does not format: the repository's own formatter ignores these
 * (`fmt.ignorePatterns` in vite.config.ts), or formats them with an override that applies only
 * inside this checkout.
 */
export const UNFORMATTED_PATHS: ReadonlyArray<RegExp> = [
  /(^|\/)pnpm-lock\.yaml$/,
  /(^|\/)routeTree\.gen\.ts$/,
  /\.graphql\.ts$/,
  /\.tsbuildinfo$/,
  /^packages\/source-control-github\/schema\//,
  /^apps\/server\/schema\//,
  /\.icon\//,
  /^\.macroscope\/ignore\.md$/,
  /^\.devcontainer\/devcontainer\.json$/,
];

/** Files whose content is never rewritten: images, fonts, archives and other binary payloads. */
export const BINARY_EXTENSIONS: Readonly<Record<string, true>> = {
  ".bin": true,
  ".bundle": true,
  ".db": true,
  ".gif": true,
  ".gz": true,
  ".icns": true,
  ".ico": true,
  ".jpeg": true,
  ".jpg": true,
  ".mp3": true,
  ".mp4": true,
  ".otf": true,
  ".pdf": true,
  ".png": true,
  ".sqlite": true,
  ".tgz": true,
  ".ttf": true,
  ".wasm": true,
  ".wav": true,
  ".webm": true,
  ".webp": true,
  ".woff": true,
  ".woff2": true,
  ".zip": true,
};

export interface ContentRule {
  readonly pattern: RegExp;
  readonly replacement: string;
  /** Applies only to paths this matches. */
  readonly onlyIn?: RegExp;
}

const rule = (pattern: RegExp, replacement: string, onlyIn?: RegExp): ContentRule =>
  onlyIn === undefined ? { pattern, replacement } : { pattern, replacement, onlyIn };

/**
 * Ordered: specific names first, then the product name, then `T3` and `t3` as a word or as one
 * part of an identifier (`t3Home`, `hasT3Mcp`, `T3_HOME`, `t3-thread`, `t3_thread_read`).
 */
export const CONTENT_RULES: ReadonlyArray<ContentRule> = [
  // Repositories and organisation.
  rule(/github\.com([/:])pingdotgg\/t3code\b/g, "github.com$1melonsmasher/noli"),
  // Case is kept: code compares and lowercases owner names.
  rule(/\bpingdotgg\b/g, "melonsmasher"),
  rule(/\bPingdotgg\b/g, "MelonSmasher"),
  rule(/\bPingDotGG\b/g, "MelonSmasher"),
  rule(/\bt3dotgg\b/g, "melonsmasher"),
  rule(/\bT3 Tools,? Inc\.?/g, "MelonSmasher"),
  rule(/\bT3 Tools\b/g, "MelonSmasher"),
  // Hosts: every *.t3.codes host is Noli's.
  rule(/\bt3\.codes\b/g, "noli.codes"),
  // Desktop app id, package scope and product name.
  rule(/\bcom\.t3tools\.t3code\b/g, "codes.noli"),
  rule(/@t3tools\//g, "@noli/"),
  rule(/\bt3tools\b/g, "noli"),
  rule(/\bT3Tools\b/g, "Noli"),
  rule(/T3 Code/g, "Noli"),
  rule(/T3CODE/g, "NOLI"),
  rule(/T3Code/g, "Noli"),
  rule(/T3code/g, "Noli"),
  rule(/t3Code/g, "noli"),
  rule(/t3code/g, "noli"),
  // T3 as an identifier part or a word. A lowercase t3 after an escaping backslash (`\t3`, a tab
  // then 3) stays; after an escaped one (`\\t3`, a literal backslash) it is a name, and so it is
  // after a whole escape sequence (`\nt3McpExtension`).
  rule(/(?<=(?<!\\)(?:\\\\)*\\[nrtbfv])t3(?![0-9])/g, "noli"),
  rule(/(?<![A-Za-z0-9])T3(?=_)/g, "NOLI"),
  rule(/(?<![A-Za-z0-9])(?<!(?<!\\)(?:\\\\)*\\)t3(?=[_-])/g, "noli"),
  rule(/(?<![A-Za-z0-9])(?<!(?<!\\)(?:\\\\)*\\)t3(?=[A-Z])/g, "noli"),
  rule(/(?<![A-Za-z0-9])T3(?=[A-Z][a-z])/g, "Noli"),
  rule(/(?<![A-Za-z0-9])T3(?=[A-Z]{2})/g, "NOLI"),
  rule(/(?<![A-Za-z0-9])(?<!(?<!\\)(?:\\\\)*\\)t3(?=[a-z])/g, "noli"),
  rule(/(?<=[a-z])T3(?![a-z0-9])/g, "Noli"),
  rule(/(?<![A-Za-z0-9])T3(?![A-Za-z0-9])/g, "Noli"),
  // Namespaced ids such as the ACP session option `_t3/session-mode`.
  rule(/(?<![A-Za-z0-9])(?<!(?<!\\)(?:\\\\)*\\)_t3(?=\/)/g, "_noli"),
  rule(/(?<=\$)t3(?=:)/g, "noli"),
  // URL-encoded ids such as `urn%3At3%3Apairing`.
  rule(/(?<=%[0-9A-Fa-f]{2})t3(?=%[0-9A-Fa-f]{2})/g, "noli"),
  // Bare t3: the command, the package, home and project directories, service keys, git refs.
  rule(/(?<![A-Za-z0-9_$])(?<!(?<!\\)(?:\\\\)*\\)t3(?![A-Za-z0-9_$])/g, "noli"),
];

/**
 * A few test files count `t1`, `t2`, `t3` (timestamps, ids); renaming the third would break the
 * sequence. In such a file bare `t3` stays unless it is clearly the product: a path, a host, a
 * command, a service key or a git ref.
 */
export const SEQUENCE_SAFE_RULES: ReadonlyArray<ContentRule> = [
  rule(/(?<=[./"'`:])t3(?=\/)/g, "noli"),
  rule(/(?<=\/\.?)t3(?![A-Za-z0-9_$])/g, "noli"),
  rule(/(?<![A-Za-z0-9_$])\.t3(?![A-Za-z0-9_$])/g, ".noli"),
  rule(/(?<![A-Za-z0-9_$])(?<!(?<!\\)(?:\\\\)*\\)t3(?= [A-Za-z])/g, "noli"),
];

/** A file counts its tees when bare `t2` appears in it. */
export const SEQUENCE_MARKER = /(?<![A-Za-z0-9_$./\\-])t2(?![A-Za-z0-9_.-])/;

/**
 * Text no rule rewrites: the version suffix of a vendored, patched package (`0.2.2-t3.4`), the
 * host import compiled into the vendored `ghostty-write-pty.wasm`, which its loader must name
 * exactly, and a thread id in a thread link (`/threads/env-2/t3`), which is data.
 */
export const PROTECTED_TEXT: ReadonlyArray<RegExp> = [
  /\d+\.\d+\.\d+-t3\.\d+/g,
  /(?<![A-Za-z0-9_])t3_write_pty(?![A-Za-z0-9_])/g,
  /(?<=\/threads\/[^/\s"'`)]+\/)t3(?![A-Za-z0-9_$-])/g,
];

/**
 * Encoded data (base64, signatures, integrity hashes) is never rewritten. A candidate run is data
 * when one stretch of it between separators is long and mixes digits with both letter cases, as
 * random encodings do and names, paths and URLs do not.
 */
export const OPAQUE_CANDIDATE = /[A-Za-z0-9+/=_-]{32,}/g;
export const isOpaqueToken = (token: string): boolean =>
  token
    .split(/[/_-]/)
    .some(
      (stretch) =>
        stretch.length >= 16 &&
        (stretch.match(/[0-9]/g)?.length ?? 0) >= 2 &&
        (stretch.match(/[A-Z]/g)?.length ?? 0) >= 2 &&
        (stretch.match(/[a-z]/g)?.length ?? 0) >= 2,
    );

/** Translation catalogs: keyed by a hash of the English text, so they are re-keyed, not rewritten. */
export const I18N_APPS: ReadonlyArray<{ readonly dir: string; readonly catalogs: string }> = [
  { dir: "apps/web", catalogs: "apps/web/src/i18n/translations" },
  { dir: "apps/desktop", catalogs: "apps/desktop/src/i18n/translations" },
];

/** What `scripts/check-identity.ts --built` scans: the built server, web and desktop bundles. */
export const BUILT_ROOTS: ReadonlyArray<string> = [
  "apps/server/dist",
  "apps/desktop/dist-electron",
];
export const BUILT_EXTENSIONS = /\.(?:mjs|cjs|js|html|json|webmanifest|css|svg|xml|desktop)$/;

/**
 * What a table module for `scripts/rebrand.ts --table` and `scripts/check-identity.ts --table`
 * exports; this module is the default. Another tree (the phone app) brings its own paths,
 * catalogs and built artifacts, and reuses the text rules above so every name stays the same.
 */
export interface RebrandTable {
  readonly REMOVED_PATHS: ReadonlyArray<string>;
  readonly KEPT_PATHS: ReadonlyArray<RegExp>;
  /**
   * Kept files that still follow their renamed directory, as a module's licence follows the
   * module: the file's name and text stay upstream's.
   */
  readonly KEPT_PATHS_FOLLOWING_DIRECTORY?: ReadonlyArray<RegExp>;
  readonly I18N_APPS: ReadonlyArray<{ readonly dir: string; readonly catalogs: string }>;
  /** Applied ahead of `CONTENT_RULES`, so they see upstream's text first. */
  readonly EXTRA_RULES?: ReadonlyArray<ContentRule>;
  readonly BUILT_ROOTS: ReadonlyArray<string>;
  readonly BUILT_EXTENSIONS: RegExp;
  /**
   * Generated third-party licence manifests the built bundles inline. Their records' `sourceUrl`s
   * name where code came from, a fork included: credit, which `--built` doesn't count. Only a
   * record's own `sourceUrl`, followed by its `version`, is exempt.
   */
  readonly BUILT_LICENCE_RECORDS?: ReadonlyArray<string>;
}
