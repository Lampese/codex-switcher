import type { Preference } from "./locale";

export function createPreferenceWriter(
  apply: (value: Preference) => void,
  persist: (value: Preference) => Promise<void>,
) {
  let confirmed: Preference = "en";
  let queue = Promise.resolve();
  let revision = 0;
  let pending = 0;
  return {
    receive(value: Preference) {
      if (pending) return;
      confirmed = value;
      apply(value);
    },
    async set(value: Preference) {
      const request = ++revision;
      pending++;
      apply(value);
      const operation = queue.then(async () => {
        await persist(value);
        confirmed = value;
      });
      queue = operation.catch(() => {});
      try {
        await operation;
      } catch (error) {
        if (request === revision) apply(confirmed);
        throw error;
      } finally {
        pending--;
      }
    },
  };
}
