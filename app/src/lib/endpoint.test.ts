import { expect, test } from "bun:test";
import { validEndpoint } from "./endpoint";

test("custom endpoints accept loopback and hosted addresses", () => {
  for (const url of ["http://localhost:11434", "http://127.0.0.1:8080/v1", "http://[::1]:8080", "https://api.example.com/v1"]) {
    expect(validEndpoint(url)).toBe(true);
  }
});

test("custom endpoints reject malformed and non-http addresses", () => {
  for (const url of ["", "not a URL", "file:///tmp/socket", "ftp://api.example.com", "javascript:alert(1)"]) {
    expect(validEndpoint(url)).toBe(false);
  }
});
