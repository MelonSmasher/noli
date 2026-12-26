/**
 * The scheduled task that is Noli's background service on Windows: upstream's definition, without
 * its launcher. Task Scheduler keeps the task itself, so no file of ours describes it.
 */
export const windowsTaskName = (userSid: string) => `Noli server ${userSid}`;

const escapeXmlText = (value: string) =>
  value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");

// conhost hides the console window, but reports exit code 0, so restart-on-failure never fires: the
// repeating trigger starts a stopped server within a minute instead. LeastPrivilege keeps an
// administrator's server unelevated, as Noli Mesh requires. Priority 5 is normal; the default is lower.
export const renderWindowsTask = (input: {
  readonly description: string;
  readonly userSid: string;
  readonly conhostPath: string;
  readonly executablePath: string;
  readonly homeDir: string;
}) =>
  [
    `<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">`,
    `  <RegistrationInfo>`,
    `    <Description>${escapeXmlText(input.description)}</Description>`,
    `  </RegistrationInfo>`,
    `  <Triggers>`,
    `    <LogonTrigger>`,
    `      <UserId>${input.userSid}</UserId>`,
    `    </LogonTrigger>`,
    `    <TimeTrigger>`,
    `      <StartBoundary>2000-01-01T00:00:00</StartBoundary>`,
    `      <Repetition>`,
    `        <Interval>PT1M</Interval>`,
    `      </Repetition>`,
    `    </TimeTrigger>`,
    `  </Triggers>`,
    `  <Principals>`,
    `    <Principal id="Author">`,
    `      <UserId>${input.userSid}</UserId>`,
    `      <LogonType>InteractiveToken</LogonType>`,
    `      <RunLevel>LeastPrivilege</RunLevel>`,
    `    </Principal>`,
    `  </Principals>`,
    `  <Settings>`,
    `    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>`,
    `    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>`,
    `    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>`,
    `    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>`,
    `    <Priority>5</Priority>`,
    `  </Settings>`,
    `  <Actions Context="Author">`,
    `    <Exec>`,
    `      <Command>${escapeXmlText(input.conhostPath)}</Command>`,
    // A Windows path holds no `"`.
    `      <Arguments>--headless "${escapeXmlText(input.executablePath)}" serve</Arguments>`,
    `      <WorkingDirectory>${escapeXmlText(input.homeDir)}</WorkingDirectory>`,
    `    </Exec>`,
    `  </Actions>`,
    `</Task>`,
    ``,
  ].join("\r\n");

/** schtasks reads undeclared UTF-8 with the ANSI code page; UTF-16LE with a BOM is read as is. */
export const encodeWindowsTask = (xml: string): Uint8Array =>
  Buffer.from(`\uFEFF${xml}`, "utf16le");

/** The numbers `Get-ScheduledTask` gives a task's state; `schtasks` prints them translated. */
export const WINDOWS_TASK_DISABLED = "1";
export const WINDOWS_TASK_RUNNING = "4";

/** Single quotes only: Windows argument quoting would escape double quotes for PowerShell's parser. */
export const windowsTaskStateScript = (taskName: string) =>
  `[int](Get-ScheduledTask -TaskPath '\\' -TaskName '${taskName}' -ErrorAction Stop).State`;
