import { T } from "gt-react";
import { CoffeeIcon, GithubIcon } from "lucide-react";

import { cn } from "../../lib/utils";
import { SidebarMenuButton, SidebarMenuItem } from "../ui/sidebar";

const REPOSITORY_URL = "https://github.com/MelonSmasher/noli";
const DONATION_URL = "https://ko-fi.com/melonsmasher";

/** Links to Noli's repository and donation page, as rows of a settings section list. */
export function ProjectLinks({ iconsOnly }: { readonly iconsOnly: boolean }) {
  const labelClass = cn("truncate", iconsOnly && "max-md:sr-only");
  return (
    <>
      <SidebarMenuItem>
        <SidebarMenuButton
          data-settings-section="github"
          render={<a href={REPOSITORY_URL} target="_blank" rel="noreferrer noopener" />}
        >
          <GithubIcon />
          <span className={labelClass}>
            <T>Fork me on GitHub</T>
          </span>
        </SidebarMenuButton>
      </SidebarMenuItem>
      <SidebarMenuItem>
        <SidebarMenuButton
          data-settings-section="donate"
          render={<a href={DONATION_URL} target="_blank" rel="noreferrer noopener" />}
        >
          <CoffeeIcon />
          <span className={labelClass}>
            <T>Buy me a coffee</T>
          </span>
        </SidebarMenuButton>
      </SidebarMenuItem>
    </>
  );
}
