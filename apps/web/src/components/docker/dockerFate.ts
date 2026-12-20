import type { DockerFate } from "@noli/client-runtime/docker/fate";
import { part, plural, type useGT } from "gt-react";

/** The words every Docker surface uses for what a thread's deletion does to a resource. */
export function dockerFateLabel(fate: DockerFate, gt: ReturnType<typeof useGT>): string {
  switch (fate.kind) {
    case "with-thread":
      return gt`Removed with the thread`;
    case "after":
      return gt`${plural({ count: fate.days }, { one: part`Removed after ${{ count: fate.days }} day`, other: part`Removed after ${{ count: fate.days }} days` })}`;
    case "project":
      return gt`Left to the project`;
  }
}
