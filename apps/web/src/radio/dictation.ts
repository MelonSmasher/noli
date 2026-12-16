import { useEffect } from "react";

export const DICTATION_RECORDING_EVENT = "noli:dictation-recording";

let recordings = 0;

/** Whether an editor records now, for a radio that starts mid-dictation. */
export const dictationRecording = () => recordings > 0;

const countRecording = (delta: 1 | -1) => {
  recordings += delta;
  window.dispatchEvent(
    new CustomEvent(DICTATION_RECORDING_EVENT, { detail: dictationRecording() }),
  );
};

/** Tells the radio while this editor records, so it ducks under the microphone. */
export function useDictationRecordingSignal(recording: boolean) {
  // oxlint-disable-next-line noli/no-unreasoned-state-sync -- announces the recording to the radio player, which lives outside React
  useEffect(() => {
    if (!recording) return;
    countRecording(1);
    return () => countRecording(-1);
  }, [recording]);
}
