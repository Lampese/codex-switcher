import assert from "node:assert/strict";
import test from "node:test";
import { readCarryChats, writeCarryChats } from "../src/lib/claudeChats.ts";

test("chats are carried over unless that was turned off or cannot be read", (t) => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, "window", previous);
    else Reflect.deleteProperty(globalThis, "window");
  });
  const stored = new Map<string, string>();
  let isAvailable = true;
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: {
      localStorage: {
        getItem(key: string) {
          if (!isAvailable) throw new Error("storage unavailable");
          return stored.get(key) ?? null;
        },
        setItem: (key: string, value: string) => void stored.set(key, value),
      },
    },
  });
  assert.equal(readCarryChats(), true);
  writeCarryChats(false);
  assert.equal(readCarryChats(), false);
  writeCarryChats(true);
  assert.equal(readCarryChats(), true);
  isAvailable = false;
  assert.equal(readCarryChats(), false);
});
