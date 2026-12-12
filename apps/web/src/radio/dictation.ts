import { useEffect } from "react";

import { DICTATION_RECORDING_EVENT } from "./player";

/** Tells the radio while this editor records, so it ducks under the microphone. */
export function useDictationRecordingSignal(recording: boolean) {
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- announces the recording to the radio player, which lives outside React
  useEffect(() => {
    if (!recording) return;
    window.dispatchEvent(new CustomEvent(DICTATION_RECORDING_EVENT, { detail: true }));
    return () => {
      window.dispatchEvent(new CustomEvent(DICTATION_RECORDING_EVENT, { detail: false }));
    };
  }, [recording]);
}
