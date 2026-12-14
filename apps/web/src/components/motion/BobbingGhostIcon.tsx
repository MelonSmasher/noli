import "~/brand/motion.css";
import { GhostIcon } from "~/components/brand/GhostIcon";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";

/** Noli's ghost bobbing while subagents run; it holds still offscreen, hidden or under reduced motion. */
export function BobbingGhostIcon(props: React.ComponentPropsWithoutRef<typeof GhostIcon>) {
  return <GhostIcon ref={observeVisibleAnimation} data-ghost-bob="" {...props} />;
}
