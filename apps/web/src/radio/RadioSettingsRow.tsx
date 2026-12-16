import { T, useGT } from "gt-react";

import { SettingsRow } from "../components/settings/settingsLayout";
import { useSearchableSetting } from "../components/settings/settingsSearch";
import { Switch } from "../components/ui/switch";
import { useRadioEnabled } from "./state";

export function RadioSettingsRow() {
  const gt = useGT();
  const setting = useSearchableSetting();
  const [enabled, setEnabled] = useRadioEnabled();
  return (
    <SettingsRow
      {...setting("radio")}
      devicePreference
      description={
        <T>
          Shows a radio player in the sidebar. Showing it does not start playback. Saved on this
          device.
        </T>
      }
      control={
        <Switch
          checked={enabled}
          onCheckedChange={setEnabled}
          aria-label={gt`Show radio in the sidebar`}
        />
      }
    />
  );
}
