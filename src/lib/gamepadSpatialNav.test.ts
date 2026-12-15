// @ts-expect-error: bun:test types require @types/bun (not installed); surfaces as unused-directive error once @types/bun lands
import { expect, test } from "bun:test";
import {
  chooseOverlayDismissAction,
  isCloseLikeLabel,
  isLabelledCloseCandidate,
  pickInitialIndex,
  pickSpatialNextIndex,
  scoreSpatialCandidate,
  type RectLike,
} from "./gamepadSpatialNav";

function R(left: number, top: number, width = 100, height = 100): RectLike {
  return { left, top, width, height };
}

const current = R(0, 0);

test("scoreSpatialCandidate: in-direction only, perpendicular x2.5 penalty", () => {
  expect(scoreSpatialCandidate(current, R(200, 0), "right")).toBe(200);
  expect(scoreSpatialCandidate(current, R(-200, 0), "right")).toBeNull();
  expect(scoreSpatialCandidate(current, R(0, 200), "right")).toBeNull();
  expect(scoreSpatialCandidate(current, R(10, 200), "down")).toBe(200 + 10 * 2.5);
  expect(scoreSpatialCandidate(current, R(60, 50), "right")).toBe(60 + 50 * 2.5);
});

test("pickSpatialNextIndex right: straight-ahead beats nearer diagonal", () => {
  const straight = R(160, 5);
  const diagonal = R(110, 100);
  expect(Math.hypot(110, 100) < Math.hypot(160, 5)).toBe(true);
  expect(pickSpatialNextIndex(current, [diagonal, straight], "right")).toBe(1);
  expect(pickSpatialNextIndex(current, [straight, diagonal], "right")).toBe(0);
});

test("pickSpatialNextIndex down/left/up pick nearest in-direction", () => {
  expect(pickSpatialNextIndex(current, [R(150, 150), R(0, 150)], "down")).toBe(1);
  expect(pickSpatialNextIndex(R(300, 0), [R(0, 0), R(150, 0)], "left")).toBe(1);
  expect(pickSpatialNextIndex(R(0, 300), [R(0, 0), R(0, 150)], "up")).toBe(1);
});

test("pickSpatialNextIndex: no wrap at edges", () => {
  expect(pickSpatialNextIndex(R(400, 0), [R(0, 0), R(200, 0)], "right")).toBeNull();
  expect(pickSpatialNextIndex(R(0, 0), [R(0, 200), R(200, 200)], "up")).toBeNull();
  expect(pickSpatialNextIndex(current, [], "right")).toBeNull();
});

test("pickSpatialNextIndex excludes the current rect itself", () => {
  expect(pickSpatialNextIndex(current, [R(0, 0), R(200, 0)], "right")).toBe(1);
  expect(pickSpatialNextIndex(current, [R(0, 0)], "right")).toBeNull();
});

test("chooseOverlayDismissAction: data-close > labelled > backdrop > none", () => {
  expect(
    chooseOverlayDismissAction({
      hasDataClose: true,
      hasLabelledClose: true,
      rootHasOnclick: true,
    }),
  ).toBe("data-close");
  expect(
    chooseOverlayDismissAction({
      hasDataClose: false,
      hasLabelledClose: true,
      rootHasOnclick: true,
    }),
  ).toBe("labelled-close");
  expect(
    chooseOverlayDismissAction({
      hasDataClose: false,
      hasLabelledClose: false,
      rootHasOnclick: true,
    }),
  ).toBe("backdrop");
  expect(
    chooseOverlayDismissAction({
      hasDataClose: false,
      hasLabelledClose: false,
      rootHasOnclick: false,
    }),
  ).toBeNull();
});

test("isCloseLikeLabel matches cancel/close words only", () => {
  expect(isCloseLikeLabel("Close")).toBe(true);
  expect(isCloseLikeLabel("Cancel")).toBe(true);
  expect(isCloseLikeLabel("Close dialog")).toBe(true);
  expect(isCloseLikeLabel("cancel download")).toBe(true);
  expect(isCloseLikeLabel("Delete")).toBe(false);
  expect(isCloseLikeLabel("Closed")).toBe(false);
  expect(isCloseLikeLabel("")).toBe(false);
  expect(isCloseLikeLabel(null)).toBe(false);
  expect(isCloseLikeLabel(undefined)).toBe(false);
});

test("isLabelledCloseCandidate: aria/title/text with short-text guard", () => {
  expect(isLabelledCloseCandidate({ ariaLabel: "Close" })).toBe(true);
  expect(isLabelledCloseCandidate({ title: "Cancel" })).toBe(true);
  expect(isLabelledCloseCandidate({ text: "Cancel" })).toBe(true);
  expect(isLabelledCloseCandidate({ text: "  Close  " })).toBe(true);
  expect(isLabelledCloseCandidate({ text: "Delete" })).toBe(false);
  expect(isLabelledCloseCandidate({ text: "×" })).toBe(false);
  expect(
    isLabelledCloseCandidate({
      text: "Delete everything and close the associated account permanently",
    }),
  ).toBe(false);
  expect(isLabelledCloseCandidate({})).toBe(false);
  expect(isLabelledCloseCandidate({ text: null })).toBe(false);
});

test("pickInitialIndex: upstream max(0,top)*2 + max(0,left) scoring", () => {
  expect(pickInitialIndex([R(100, 0), R(0, 50), R(0, 0)])).toBe(2);
  expect(pickInitialIndex([R(10, -50), R(5, 0)])).toBe(1);
  expect(pickInitialIndex([R(30, 10), R(10, 20)])).toBe(0);
  expect(pickInitialIndex([])).toBeNull();
});