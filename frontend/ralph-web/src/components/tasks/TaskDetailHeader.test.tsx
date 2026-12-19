/**
 * TaskDetailHeader Component Tests
 *
 * Tests for the TaskDetailHeader component that displays:
 * - Left side: Back navigation button ("← Back to Tasks")
 * - Right side: Delete button (for failed/closed) + Status-based action button (Cancel/Retry/Run)
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { TaskDetailHeader, type TaskDetailHeaderProps } from "./TaskDetailHeader";

describe("TaskDetailHeader", () => {
  const defaultProps: TaskDetailHeaderProps = {
    status: "open",
    onBack: vi.fn(),
    onAction: vi.fn(),
  };

  function renderHeader(overrides: Partial<TaskDetailHeaderProps> = {}) {
    return render(<TaskDetailHeader {...defaultProps} {...overrides} />);
  }

  beforeEach(() => {
    vi.clearAllMocks();
  });

  describe("back navigation", () => {
    it("shows a back button with spaced arrow and text", () => {
      renderHeader();
      const backButton = screen.getByRole("button", { name: /back to tasks/i });
      expect(backButton).toBeInTheDocument();
      expect(document.querySelector(".lucide-arrow-left")).toBeInTheDocument();
      expect(backButton).toHaveClass("gap-1");
    });

    it("calls onBack when back button is clicked", () => {
      const onBack = vi.fn();
      renderHeader({ onBack });

      const backButton = screen.getByRole("button", { name: /back to tasks/i });
      fireEvent.click(backButton);

      expect(onBack).toHaveBeenCalledTimes(1);
    });
  });

  describe("status-based action buttons", () => {
    describe("when status is 'running'", () => {
      it("renders Cancel button with destructive variant", () => {
        renderHeader({ status: "running" });

        const cancelButton = screen.getByRole("button", { name: /cancel/i });
        expect(cancelButton).toBeInTheDocument();
        // Destructive variant typically has red styling
        expect(cancelButton).toHaveClass("bg-destructive");
      });

      it("calls onAction with 'cancel' when Cancel is clicked", () => {
        const onAction = vi.fn();
        renderHeader({ status: "running", onAction });

        const cancelButton = screen.getByRole("button", { name: /cancel/i });
        fireEvent.click(cancelButton);

        expect(onAction).toHaveBeenCalledWith("cancel");
      });
    });

    describe("when status is 'failed'", () => {
      it("renders Retry button", () => {
        renderHeader({ status: "failed" });

        const retryButton = screen.getByRole("button", { name: /retry/i });
        expect(retryButton).toBeInTheDocument();
      });

      it("calls onAction with 'retry' when Retry is clicked", () => {
        const onAction = vi.fn();
        renderHeader({ status: "failed", onAction });

        const retryButton = screen.getByRole("button", { name: /retry/i });
        fireEvent.click(retryButton);

        expect(onAction).toHaveBeenCalledWith("retry");
      });
    });

    describe("when status is 'open'", () => {
      it("renders Run button with primary variant", () => {
        renderHeader({ status: "open" });

        const runButton = screen.getByRole("button", { name: /run/i });
        expect(runButton).toBeInTheDocument();
        // Primary variant typically has primary color
        expect(runButton).toHaveClass("bg-primary");
      });

      it("calls onAction with 'run' when Run is clicked", () => {
        const onAction = vi.fn();
        renderHeader({ status: "open", onAction });

        const runButton = screen.getByRole("button", { name: /run/i });
        fireEvent.click(runButton);

        expect(onAction).toHaveBeenCalledWith("run");
      });
    });

    describe("when status is 'completed'", () => {
      it("does not render any action button", () => {
        renderHeader({ status: "completed" });

        // Should have back button but no action buttons
        expect(screen.getByRole("button", { name: /back to tasks/i })).toBeInTheDocument();
        expect(screen.queryByRole("button", { name: /run/i })).not.toBeInTheDocument();
        expect(screen.queryByRole("button", { name: /cancel/i })).not.toBeInTheDocument();
        expect(screen.queryByRole("button", { name: /retry/i })).not.toBeInTheDocument();
      });
    });

    describe("when status is 'closed'", () => {
      it("does not render any action button", () => {
        renderHeader({ status: "closed" });

        // Should have back button but no action buttons
        expect(screen.getByRole("button", { name: /back to tasks/i })).toBeInTheDocument();
        expect(screen.queryByRole("button", { name: /run/i })).not.toBeInTheDocument();
        expect(screen.queryByRole("button", { name: /cancel/i })).not.toBeInTheDocument();
        expect(screen.queryByRole("button", { name: /retry/i })).not.toBeInTheDocument();
      });
    });
  });

  describe("layout", () => {
    it("aligns back and action buttons on opposite sides", () => {
      renderHeader({ status: "open" });
      const backButton = screen.getByRole("button", { name: /back to tasks/i });
      const outerContainer = backButton.parentElement?.parentElement;
      expect(outerContainer).toHaveClass("flex");
      expect(outerContainer).toHaveClass("justify-between");
      const container = screen.getByRole("button", { name: /back to tasks/i }).parentElement;
      expect(container).toHaveClass("items-center");
    });
  });

  describe("when onAction is not provided", () => {
    it("action buttons are disabled when onAction is undefined", () => {
      render(<TaskDetailHeader status="open" onBack={vi.fn()} />);

      const runButton = screen.getByRole("button", { name: /run/i });
      expect(runButton).toBeDisabled();
    });
  });

  describe("loading states", () => {
    it("disables action button when isActionPending is true", () => {
      renderHeader({ status: "open", isActionPending: true });

      const runButton = screen.getByRole("button", { name: /run/i });
      expect(runButton).toBeDisabled();
    });

    it("shows loading indicator when isActionPending is true", () => {
      renderHeader({ status: "running", isActionPending: true });

      // Loader2 icon from lucide-react with animate-spin
      expect(document.querySelector(".lucide-loader-2")).toBeInTheDocument();
      expect(document.querySelector(".animate-spin")).toBeInTheDocument();
    });
  });

  describe("delete button", () => {
    it("shows the destructive delete button beside Retry", () => {
      renderHeader({ status: "failed", showDelete: true, onDelete: vi.fn() });
      const deleteButton = screen.getByRole("button", { name: /delete/i });
      expect(deleteButton).toBeInTheDocument();
      expect(deleteButton).toHaveClass("bg-destructive");
      const retryButton = screen.getByRole("button", { name: /retry/i });
      expect(retryButton).toBeInTheDocument();
      expect(deleteButton.parentElement).toBe(retryButton.parentElement);
      expect(deleteButton.parentElement).toHaveClass("flex", "gap-2");
    });

    it("does not render delete button when showDelete is false", () => {
      renderHeader({ status: "failed", showDelete: false });

      expect(screen.queryByRole("button", { name: /delete/i })).not.toBeInTheDocument();
    });

    it("does not render delete button when showDelete is not provided", () => {
      renderHeader({ status: "failed" });

      expect(screen.queryByRole("button", { name: /delete/i })).not.toBeInTheDocument();
    });

    it("calls onDelete when delete button is clicked", () => {
      const onDelete = vi.fn();
      renderHeader({ status: "failed", showDelete: true, onDelete });

      const deleteButton = screen.getByRole("button", { name: /delete/i });
      fireEvent.click(deleteButton);

      expect(onDelete).toHaveBeenCalledTimes(1);
    });

    it("disables delete button when onDelete is not provided", () => {
      renderHeader({ status: "failed", showDelete: true });

      const deleteButton = screen.getByRole("button", { name: /delete/i });
      expect(deleteButton).toBeDisabled();
    });

    it("disables delete and shows a spinner while pending", () => {
      renderHeader({
        status: "failed",
        showDelete: true,
        onDelete: vi.fn(),
        isDeletePending: true,
      });
      const deleteButton = screen.getByRole("button", { name: /delete/i });
      expect(deleteButton).toBeDisabled();
      expect(document.querySelector(".lucide-loader-2")).toBeInTheDocument();
    });

    it("shows trash icon when not deleting", () => {
      renderHeader({
        status: "failed",
        showDelete: true,
        onDelete: vi.fn(),
        isDeletePending: false,
      });

      expect(document.querySelector(".lucide-trash-2")).toBeInTheDocument();
    });

    it("shows delete button for closed status", () => {
      renderHeader({ status: "closed", showDelete: true, onDelete: vi.fn() });

      expect(screen.getByRole("button", { name: /delete/i })).toBeInTheDocument();
    });
  });
});
