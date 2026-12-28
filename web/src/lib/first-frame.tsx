import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";

const FirstFrame = createContext<{ confirmed: boolean; mark: () => void } | null>(null);

function readConfirmation(key: string) {
  try {
    return Boolean(localStorage.getItem(key));
  } catch {
    return false;
  }
}

export function FirstFrameProvider({ user, children }: { user: string; children: ReactNode }) {
  // The old global flag has no owner, so it cannot be attributed to this user.
  const key = `wvp.onboarding.firstFrame.${user}`;
  const [confirmed, setConfirmed] = useState(() => readConfirmation(key));

  useEffect(() => {
    function sync(event: StorageEvent) {
      if (event.key === key || event.key === null) setConfirmed(readConfirmation(key));
    }
    window.addEventListener("storage", sync);
    return () => window.removeEventListener("storage", sync);
  }, [key]);

  const mark = useCallback(() => {
    setConfirmed(true);
    try {
      if (!localStorage.getItem(key)) localStorage.setItem(key, new Date().toISOString());
    } catch {
      // Keep the current session usable when persistent storage is disabled.
    }
  }, [key]);

  return <FirstFrame.Provider value={{ confirmed, mark }}>{children}</FirstFrame.Provider>;
}

export function useFirstFrame() {
  const state = useContext(FirstFrame);
  if (!state) throw new Error("Missing FirstFrameProvider");
  return state;
}
