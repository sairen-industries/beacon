import { describe, expect, it } from "vitest";
import { curlExamples, pingUrl } from "./ping-url";

describe("pingUrl", () => {
  it("joins the page's origin and the ping path", () => {
    expect(pingUrl("https://b.example.com", "/ping/abc")).toBe("https://b.example.com/ping/abc");
  });
  it("never doubles the slash between them", () => {
    expect(pingUrl("https://b.example.com/", "/ping/abc")).toBe("https://b.example.com/ping/abc");
    expect(pingUrl("http://127.0.0.1:8080", "/ping/q3M1x0y7Vb2dQeFhK9sTzA")).toBe(
      "http://127.0.0.1:8080/ping/q3M1x0y7Vb2dQeFhK9sTzA",
    );
  });
});

describe("curlExamples", () => {
  it("gives a bare check-in and a job that reports its failure", () => {
    const url = "https://b.example.com/ping/abc";
    expect(curlExamples(url)).toEqual([
      "curl -fsS -m 10 --retry 3 --retry-connrefused https://b.example.com/ping/abc",
      "./backup.sh && curl -fsS -m 10 --retry 3 --retry-connrefused https://b.example.com/ping/abc || curl -fsS -m 10 --retry 3 --retry-connrefused https://b.example.com/ping/abc/fail",
    ]);
  });
});
