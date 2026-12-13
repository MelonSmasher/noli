import { RefreshCwIcon } from "lucide-react";
import { cva, type VariantProps } from "class-variance-authority";

import { BrailleSpinner } from "~/components/motion/BrailleSpinner";
import { cn } from "~/lib/utils";

// No default size: inside a Button the parent's svg rule sizes the glyph.
const refreshIconVariants = cva("", {
  variants: {
    size: {
      xs: "size-3",
      sm: "size-3.5",
      md: "size-4",
      lg: "size-5",
    },
  },
});

export function RefreshIcon({
  refreshing = false,
  className,
  size,
  ...props
}: React.ComponentPropsWithoutRef<"svg"> &
  VariantProps<typeof refreshIconVariants> & { refreshing?: boolean }) {
  const Icon = refreshing ? BrailleSpinner : RefreshCwIcon;
  return <Icon aria-hidden className={cn(refreshIconVariants({ size }), className)} {...props} />;
}
