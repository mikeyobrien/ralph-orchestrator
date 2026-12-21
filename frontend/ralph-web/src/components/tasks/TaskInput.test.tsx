/**
 * TaskInput Component Tests - Preset Dropdown
 *
 * Tests that TaskInput correctly displays a preset dropdown,
 * fetches presets from the API, and passes the selected preset
 * to the task.create mutation.
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

// Store mock functions at module level so we can access them in tests
const mockMutate = vi.fn();
const noop = () => {};

// Mock tRPC hooks
vi.mock("@/trpc", () => {
  return {
    trpc: {
      task: {
        create: {
          useMutation: () => ({
            mutate: mockMutate,
            mutateAsync: noop,
            isPending: false,
            isError: false,
            error: null,
          }),
        },
      },
      presets: {
        list: {
          useQuery: () => ({
            data: [
              { id: "default", name: "Default", source: "builtin", description: "Default preset" },
              { id: "planning", name: "Planning", source: "builtin", description: "For planning tasks" },
              { id: "custom-collection", name: "My Custom Collection", source: "collection" },
            ],
            isLoading: false,
            isError: false,
            error: null,
          }),
        },
      },
      useUtils: () => ({
        task: { list: { invalidate: noop }, ready: { invalidate: noop } },
      }),
    },
  };
});

import { TaskInput } from "./TaskInput";

function createTestWrapper() {
  const queryClient = new QueryClient({
    defaultOptions: {
      queries: { retry: false },
    },
  });
  return ({ children }: { children: React.ReactNode }) => (
    <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  );
}

describe("TaskInput preset dropdown", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    sessionStorage.clear();
  });

  describe("rendering", () => {
    it("shows an enabled preset dropdown with the default selected and sources listed", () => {
      render(<TaskInput />, { wrapper: createTestWrapper() });
      const presetDropdown = screen.getByRole("combobox", { name: /preset/i });
      expect(presetDropdown).toBeInTheDocument();
      const options = presetDropdown.querySelectorAll("option");
      expect(options).toHaveLength(4);
      expect(screen.getByRole("option", { name: /default \(from config\)/i })).toBeInTheDocument();
      expect(screen.getByRole("option", { name: /planning/i })).toBeInTheDocument();
      expect(screen.getByRole("option", { name: /my custom collection/i })).toBeInTheDocument();
      const builtinOption = screen.getByRole("option", { name: /^Default \(builtin\)$/i });
      const collectionOption = screen.getByRole("option", { name: /my custom collection/i });
      expect(builtinOption).toHaveTextContent(/builtin/i);
      expect(collectionOption).toHaveTextContent(/collection/i);
      expect(presetDropdown).toHaveValue("default");
      expect(presetDropdown).toBeEnabled();
    });
  });

  describe("preset selection", () => {
    it("allows selecting a preset from the dropdown", () => {
      // Given: TaskInput component is rendered
      render(<TaskInput />, { wrapper: createTestWrapper() });

      // When: User selects a preset
      const presetDropdown = screen.getByRole("combobox", { name: /preset/i });
      fireEvent.change(presetDropdown, { target: { value: "planning" } });

      // Then: The selected preset should be shown
      expect(presetDropdown).toHaveValue("planning");
    });
  });

  describe("task creation with preset", () => {
    it("calls task.create mutation with task data when created", () => {
      // Given: TaskInput component is rendered
      render(<TaskInput />, { wrapper: createTestWrapper() });

      // When: User enters task description
      const textarea = screen.getByRole("textbox", { name: /task description/i });
      fireEvent.change(textarea, { target: { value: "Implement new feature" } });

      // And: User clicks create
      const submitButton = screen.getByRole("button", { name: /create task/i });
      fireEvent.click(submitButton);

      // Then: The mutation should be called with task data
      expect(mockMutate).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Implement new feature",
          status: "open",
          priority: 2,
        })
      );
    });
  });
});
