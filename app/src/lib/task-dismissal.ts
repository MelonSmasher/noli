import { TaskDismissalTiming } from "@melonsmasher/noli-presentation/timeline";

/** App-wide, so observed completion times survive composer remounts and thread changes. */
export const taskDismissal = new TaskDismissalTiming(() => Date.now());
