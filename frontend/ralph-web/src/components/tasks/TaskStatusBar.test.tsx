/**
 * TaskStatusBar Component Tests
 *
 * Tests for the TaskStatusBar component that displays:
 * - Status badge with color-coded indicator based on task status
 * - Optional loop badge (clickable, links to loop detail page)
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { TaskStatusBar } from "./TaskStatusBar";

// Mock react-router-dom for navigation testing
const mockNavigate = vi.fn();
vi.mock("react-router-dom", () => ({
  useNavigate: () => mockNavigate,
}));

describe("TaskStatusBar", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  describe("status badge", () => {
    it("shows the Open badge without a loop", () => {
      render(<TaskStatusBar status="open" />);
      const badge = screen.getByText("Open").closest('[class*="badge"]');
      expect(badge).toBeInTheDocument();
      expect(screen.getByText("Open")).toBeInTheDocument();
      expect(screen.queryByText(/loop/i)).not.toBeInTheDocument();
    });

    it("shows Running with a spinner", () => {
      render(<TaskStatusBar status="running" />);
      expect(screen.getByText("Running")).toBeInTheDocument();
      expect(document.querySelector(".animate-spin")).toBeInTheDocument();
    });

    it("shows Completed with an icon", () => {
      render(<TaskStatusBar status="completed" />);
      expect(screen.getByText("Completed")).toBeInTheDocument();
      expect(document.querySelector("[class*='lucide']")).toBeInTheDocument();
    });

    it("displays 'Failed' with destructive/red styling for failed status", () => {
      render(<TaskStatusBar status="failed" />);

      expect(screen.getByText("Failed")).toBeInTheDocument();
      // Failed status should have destructive variant
      const badge = screen.getByText("Failed").closest('[class*="badge"]');
      expect(badge).toHaveClass("bg-destructive");
    });

    it("displays 'Closed' for closed status", () => {
      render(<TaskStatusBar status="closed" />);

      expect(screen.getByText("Closed")).toBeInTheDocument();
    });
  });

  describe("loop badge", () => {
    it("aligns running status and loop badges in a spaced row", () => {
      render(
        <TaskStatusBar
          status="running"
          loopId="loop-123"
          loopStatus="running"
        />
      );
      expect(screen.getByText("running")).toBeInTheDocument();
      const container = screen.getByText("Running").closest("div")?.parentElement;
      expect(container).toHaveClass("flex");
      expect(container).toHaveClass("gap-2");
      expect(container).toHaveClass("items-center");
    });

    it("loop badge is clickable and navigates to loop detail", () => {
      render(
        <TaskStatusBar
          status="running"
          loopId="loop-123"
          loopStatus="running"
        />
      );

      // Find the loop badge and click it
      const loopBadge = screen.getByRole("button");
      fireEvent.click(loopBadge);

      expect(mockNavigate).toHaveBeenCalledWith("/loops/loop-123");
    });

    it("does not render loop badge when loopId is provided but loopStatus is not", () => {
      render(<TaskStatusBar status="open" loopId="loop-123" />);

      // LoopBadge returns null when status is null/undefined
      expect(screen.queryByRole("button")).not.toBeInTheDocument();
    });

    it("shows 'Loop:' prefix in loop badge by default", () => {
      render(
        <TaskStatusBar
          status="running"
          loopId="loop-123"
          loopStatus="queued"
        />
      );

      expect(screen.getByText("Loop:")).toBeInTheDocument();
    });
  });

  describe("className prop", () => {
    it("applies additional className to container", () => {
      render(<TaskStatusBar status="open" className="custom-class" />);

      // Find container and check for custom class
      const container = screen.getByText("Open").closest("div")?.parentElement;
      expect(container).toHaveClass("custom-class");
    });
  });
});
