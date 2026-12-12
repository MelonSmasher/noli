import type { ReactNode } from "react";

import { RowIcon } from "../components/onboarding/WelcomeAgentSetup";

/** One band of the first run, laid out like the Welcome page's: label left, rows right. */
export function FirstRunBand({
  title,
  children,
}: {
  readonly title: string;
  readonly children: ReactNode;
}) {
  return (
    <section className="grid gap-x-10 border-b border-border/60 py-4 sm:grid-cols-[6rem_minmax(0,1fr)]">
      <h2 className="text-sm leading-10 text-muted-foreground">{title}</h2>
      <div className="min-w-0">{children}</div>
    </section>
  );
}

/** A row in a band, lined up with the agent rows below it. */
export function FirstRunRow({
  icon,
  title,
  detail,
  trailing,
  children,
}: {
  readonly icon: ReactNode;
  readonly title: ReactNode;
  readonly detail?: ReactNode;
  readonly trailing?: ReactNode;
  readonly children?: ReactNode;
}) {
  return (
    <div className="py-1">
      <div className="flex min-h-10 items-center gap-3">
        <RowIcon>{icon}</RowIcon>
        <div className="min-w-0 flex-1">
          <span className="block truncate text-sm font-medium text-foreground">{title}</span>
          {detail ? (
            <div className="text-xs leading-relaxed break-words text-muted-foreground">
              {detail}
            </div>
          ) : null}
        </div>
        {trailing ? (
          <div className="flex shrink-0 flex-wrap justify-end gap-2">{trailing}</div>
        ) : null}
      </div>
      {children ? <div className="pl-8">{children}</div> : null}
    </div>
  );
}

export function FirstRunNote({ children }: { readonly children: ReactNode }) {
  return <p className="pl-8 text-xs text-muted-foreground">{children}</p>;
}
