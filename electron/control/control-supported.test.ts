import { describe, expect, it } from "vitest";
import { controlSupported } from "./control-supported";

describe("controlSupported", () => {
  it("is on wherever hooks run and on Windows, which has no hook scripts", () => {
    expect(controlSupported("darwin")).toBe(true);
    expect(controlSupported("linux")).toBe(true);
    expect(controlSupported("win32")).toBe(true);
  });
});
