/**
 * TRPC Router Configuration
 *
 * Defines the TRPC router with task-related procedures.
 * Uses the existing TaskRepository for data access.
 */

import { initTRPC, TRPCError } from "@trpc/server";
import { z } from "zod";
import { TaskRepository, SettingsRepository, TaskLogRepository, CollectionRepository } from "../repositories";
import { SettingsService } from "../services/SettingsService";
import { TaskBridge, type EnqueueResult } from "../services/TaskBridge";
import { LoopsManager } from "../services/LoopsManager";
import { PlanningService } from "../services/PlanningService";
import { CollectionService } from "../services/CollectionService";
import { BetterSQLite3Database } from "drizzle-orm/better-sqlite3";
import * as schema from "../db/schema";
import * as fs from "fs";
import * as path from "path";
import YAML from "yaml";

/**
 * Context passed to all TRPC procedures
 */
export interface Context {
  taskRepository: TaskRepository;
  taskLogRepository: TaskLogRepository;
  settingsService: SettingsService;
  collectionService: CollectionService;
  taskBridge?: TaskBridge;
  loopsManager?: LoopsManager;
  planningService?: PlanningService;
}

/**
 * Create context from database instance
 * @param db - Database instance
 * @param taskBridge - Optional TaskBridge for task execution
 * @param loopsManager - Optional LoopsManager for loop operations
 * @param planningService - Optional PlanningService for planning sessions
 */
export function createContext(
  db: BetterSQLite3Database<typeof schema>,
  taskBridge?: TaskBridge,
  loopsManager?: LoopsManager,
  planningService?: PlanningService
): Context {
  const settingsRepository = new SettingsRepository(db);
  const collectionRepository = new CollectionRepository(db);
  return {
    taskRepository: new TaskRepository(db),
    taskLogRepository: new TaskLogRepository(db),
    settingsService: new SettingsService(settingsRepository),
    collectionService: new CollectionService(collectionRepository),
    taskBridge,
    loopsManager,
    planningService,
  };
}

const t = initTRPC.context<Context>().create();

export const router = t.router;
export const publicProcedure = t.procedure;
const byId = publicProcedure.input(z.object({ id: z.string() }));

function requireService<T>(service: T | undefined, name: string): T {
  if (!service) {
    throw new TRPCError({
      code: "INTERNAL_SERVER_ERROR",
      message: `${name} is not configured`,
    });
  }
  return service;
}

function requireRecord<T>(kind: "Task" | "Collection", id: string, value: T): NonNullable<T> {
  if (!value) {
    throw new TRPCError({
      code: "NOT_FOUND",
      message: `${kind} with id '${id}' not found`,
    });
  }
  return value;
}

function checkTaskResult(result: EnqueueResult, action: "enqueue" | "retry" | "cancel") {
  if (!result.success) {
    throw new TRPCError({
      code: "BAD_REQUEST",
      message: result.error || `Failed to ${action} task`,
    });
  }
}

/**
 * Task router - CRUD operations for tasks
 */
export const taskRouter = router({
  /**
   * List all tasks, optionally filtered by status and archival state
   */
  list: publicProcedure
    .input(
      z
        .object({
          status: z.string().optional(),
          includeArchived: z.boolean().default(false).optional(),
        })
        .optional()
    )
    .query(({ ctx, input }) => {
      return ctx.taskRepository.findAll(input?.status, input?.includeArchived);
    }),

  /**
   * Get a single task by ID
   */
  get: byId.query(({ ctx, input }) => {
    return requireRecord("Task", input.id, ctx.taskRepository.findById(input.id));
  }),

  /**
   * Get tasks that are ready to be worked on (not blocked)
   */
  ready: publicProcedure.query(({ ctx }) => {
    return ctx.taskRepository.findReady();
  }),

  /**
   * Create a new task and auto-execute it
   */
  create: publicProcedure
    .input(
      z.object({
        id: z.string(),
        title: z.string().min(1),
        status: z.string().default("open"),
        priority: z.number().int().min(1).max(5).default(2),
        blockedBy: z.string().nullable().optional(),
        autoExecute: z.boolean().default(true),
        preset: z.string().optional(),
      })
    )
    .mutation(({ ctx, input }) => {
      const { autoExecute, preset, ...taskData } = input;
      const task = ctx.taskRepository.create(taskData);

      // Auto-execute the task if requested and bridge is available
      if (autoExecute && ctx.taskBridge && !task.blockedBy) {
        ctx.taskBridge.enqueueTask(task, preset);
        // Return the updated task with pending status
        return ctx.taskRepository.findById(task.id) ?? task;
      }

      return task;
    }),

  /**
   * Run a specific task (enqueue for execution)
   */
  run: byId.mutation(({ ctx, input }) => {
    const bridge = requireService(ctx.taskBridge, "Task execution");
    const task = requireRecord("Task", input.id, ctx.taskRepository.findById(input.id));

    const result = bridge.enqueueTask(task);
    checkTaskResult(result, "enqueue");

    return {
      success: true,
      queuedTaskId: result.queuedTaskId,
      task: ctx.taskRepository.findById(input.id),
    };
  }),

  /**
   * Run all pending tasks
   */
  runAll: publicProcedure.mutation(({ ctx }) => {
    const bridge = requireService(ctx.taskBridge, "Task execution");
    const { enqueued, errors } = bridge.enqueueAllPending();
    return { enqueued, errors };
  }),

  /**
   * Retry a failed task
   */
  retry: byId.mutation(({ ctx, input }) => {
    const bridge = requireService(ctx.taskBridge, "Task execution");
    const result = bridge.retryTask(input.id);
    checkTaskResult(result, "retry");

    return {
      success: true,
      queuedTaskId: result.queuedTaskId,
      task: ctx.taskRepository.findById(input.id),
    };
  }),

  /**
   * Get execution status for a task
   */
  executionStatus: byId.query(({ ctx, input }) => {
    if (!ctx.taskBridge) {
      return { isQueued: false };
    }

    return ctx.taskBridge.getExecutionStatus(input.id);
  }),

  /**
   * Cancel a running task
   */
  cancel: byId.mutation(({ ctx, input }) => {
    const bridge = requireService(ctx.taskBridge, "Task execution");
    const result = bridge.cancelTask(input.id);
    checkTaskResult(result, "cancel");

    return {
      success: true,
      task: ctx.taskRepository.findById(input.id),
    };
  }),

  /**
   * Update an existing task
   */
  update: publicProcedure
    .input(
      z.object({
        id: z.string(),
        title: z.string().min(1).optional(),
        status: z.string().optional(),
        priority: z.number().int().min(1).max(5).optional(),
        blockedBy: z.string().nullable().optional(),
      })
    )
    .mutation(({ ctx, input }) => {
      const { id, ...updates } = input;
      return requireRecord("Task", id, ctx.taskRepository.update(id, updates));
    }),

  /**
   * Close a task
   */
  close: byId.mutation(({ ctx, input }) => {
    return requireRecord("Task", input.id, ctx.taskRepository.close(input.id));
  }),

  /**
   * Archive a task
   */
  archive: byId.mutation(({ ctx, input }) => {
    return requireRecord("Task", input.id, ctx.taskRepository.archive(input.id));
  }),

  /**
   * Unarchive a task
   */
  unarchive: byId.mutation(({ ctx, input }) => {
    return requireRecord("Task", input.id, ctx.taskRepository.unarchive(input.id));
  }),

  /**
   * Delete a task
   *
   * Security: Only allows deletion of tasks in terminal states (failed, closed)
   * to prevent accidental data loss from running or pending tasks.
   */
  delete: byId.mutation(({ ctx, input }) => {
    // First verify the task exists and check its state
    const task = requireRecord("Task", input.id, ctx.taskRepository.findById(input.id));

    // Only allow deletion of tasks in terminal states
    const deletableStates = ["failed", "closed"];
    if (!deletableStates.includes(task.status)) {
      throw new TRPCError({
        code: "PRECONDITION_FAILED",
        message: `Cannot delete task in '${task.status}' state. Only failed or closed tasks can be deleted.`,
      });
    }

    const deleted = ctx.taskRepository.delete(input.id);
    if (!deleted) {
      throw new TRPCError({
        code: "INTERNAL_SERVER_ERROR",
        message: `Failed to delete task '${input.id}'`,
      });
    }
    return { success: true };
  }),

  /**
   * Delete all tasks and task logs.
   */
  clearAll: publicProcedure.mutation(({ ctx }) => {
    const deletedLogs = ctx.taskLogRepository.deleteAll();
    const deletedTasks = ctx.taskRepository.deleteAll();
    return { success: true, deletedTasks, deletedLogs };
  }),
});

/**
 * Hat router - operations for managing hats (operational roles)
 */
export const hatRouter = router({
  /**
   * List all hat definitions from settings
   */
  list: publicProcedure.query(({ ctx }) => {
    const definitions = ctx.settingsService.getHatDefinitions();
    const activeHat = ctx.settingsService.getActiveHat();

    // Convert map to array with active status
    return Object.entries(definitions).map(([key, hat]) => ({
      key,
      ...hat,
      isActive: key === activeHat,
    }));
  }),

  /**
   * Get the currently active hat
   */
  getActive: publicProcedure.query(({ ctx }) => {
    const activeKey = ctx.settingsService.getActiveHat();
    const definition = ctx.settingsService.getActiveHatDefinition();

    return {
      key: activeKey,
      definition: definition ?? null,
    };
  }),

  /**
   * Get a specific hat by key
   */
  get: publicProcedure.input(z.object({ key: z.string() })).query(({ ctx, input }) => {
    const hat = ctx.settingsService.getHat(input.key);
    if (!hat) {
      throw new TRPCError({
        code: "NOT_FOUND",
        message: `Hat '${input.key}' not found`,
      });
    }
    const activeKey = ctx.settingsService.getActiveHat();
    return {
      key: input.key,
      ...hat,
      isActive: input.key === activeKey,
    };
  }),

  /**
   * Set the active hat
   */
  setActive: publicProcedure.input(z.object({ key: z.string() })).mutation(({ ctx, input }) => {
    const hat = ctx.settingsService.getHat(input.key);
    if (!hat) {
      throw new TRPCError({
        code: "NOT_FOUND",
        message: `Hat '${input.key}' not found`,
      });
    }
    ctx.settingsService.setActiveHat(input.key);
    return { success: true, activeHat: input.key };
  }),

  /**
   * Save (create or update) a hat
   */
  save: publicProcedure
    .input(
      z.object({
        key: z.string().min(1),
        name: z.string().min(1),
        description: z.string(),
        triggersOn: z.array(z.string()),
        publishes: z.array(z.string()),
        instructions: z.string().optional(),
      })
    )
    .mutation(({ ctx, input }) => {
      const { key, ...definition } = input;
      ctx.settingsService.setHat(key, definition);
      return { success: true, key };
    }),

  /**
   * Delete a hat
   */
  delete: publicProcedure.input(z.object({ key: z.string() })).mutation(({ ctx, input }) => {
    const deleted = ctx.settingsService.deleteHat(input.key);
    if (!deleted) {
      throw new TRPCError({
        code: "NOT_FOUND",
        message: `Hat '${input.key}' not found`,
      });
    }
    return { success: true };
  }),
});

/**
 * Loops router - operations for managing ralph loops
 */
export const loopsRouter = router({
  /**
   * List all loops, optionally including terminal states
   */
  list: publicProcedure
    .input(
      z
        .object({
          includeTerminal: z.boolean().default(false).optional(),
        })
        .optional()
    )
    .query(async ({ ctx, input }) => {
      const manager = requireService(ctx.loopsManager, "LoopsManager");
      const loops = await manager.listLoops();

      // Filter out terminal states unless requested
      const filteredLoops = !input?.includeTerminal
        ? loops.filter((loop) => !["merged", "discarded"].includes(loop.status))
        : loops;

      // Enrich worktree loops with merge button state
      return await Promise.all(
        filteredLoops.map(async (loop) => {
          // Only worktree loops (not in-place) need merge button state
          if (loop.location === "(in-place)") {
            return loop;
          }
          const mergeButtonState = await manager.getMergeButtonState(loop.id);
          return { ...loop, mergeButtonState };
        })
      );
    }),

  /**
   * Get manager status (running state, interval, last processed time)
   */
  managerStatus: publicProcedure.query(({ ctx }) => {
    if (!ctx.loopsManager) {
      return { running: false, intervalMs: 0 };
    }
    return ctx.loopsManager.getStatus();
  }),

  /**
   * Process the merge queue
   */
  process: publicProcedure.mutation(async ({ ctx }) => {
    const manager = requireService(ctx.loopsManager, "LoopsManager");
    await manager.processMergeQueue();
    return { success: true };
  }),

  /**
   * Prune stale loops from crashed processes
   */
  prune: publicProcedure.mutation(async ({ ctx }) => {
    const manager = requireService(ctx.loopsManager, "LoopsManager");
    await manager.pruneStale();
    return { success: true };
  }),

  /**
   * Retry a failed merge with optional user steering input.
   * Steering input provides guidance to the merge-ralph process
   * for resolving conflicts or making merge decisions.
   */
  retry: publicProcedure
    .input(z.object({ id: z.string(), steeringInput: z.string().optional() }))
    .mutation(async ({ ctx, input }) => {
      const manager = requireService(ctx.loopsManager, "LoopsManager");
      await manager.retryMerge(input.id, input.steeringInput);
      return { success: true };
    }),

  /**
   * Discard a stuck loop
   */
  discard: byId.mutation(async ({ ctx, input }) => {
    const manager = requireService(ctx.loopsManager, "LoopsManager");
    await manager.discardLoop(input.id);
    return { success: true };
  }),

  /**
   * Stop a running loop
   */
  stop: publicProcedure
    .input(z.object({ id: z.string(), force: z.boolean().optional() }))
    .mutation(async ({ ctx, input }) => {
      const manager = requireService(ctx.loopsManager, "LoopsManager");
      await manager.stopLoop(input.id, input.force);
      return { success: true };
    }),

  /**
   * Force merge a loop
   */
  merge: publicProcedure
    .input(z.object({ id: z.string(), force: z.boolean().optional() }))
    .mutation(async ({ ctx, input }) => {
      const manager = requireService(ctx.loopsManager, "LoopsManager");
      await manager.mergeLoop(input.id, input.force);
      return { success: true };
    }),

  /**
   * Trigger a merge task for a worktree loop.
   * Creates a new task with a predefined merge prompt and auto-executes it.
   * This implements the "Merge Loop as Task" UX pattern where merges are
   * visible as tasks in the task list with full execution tracking.
   */
  triggerMergeTask: publicProcedure
    .input(z.object({ loopId: z.string() }))
    .mutation(async ({ ctx, input }) => {
      const manager = requireService(ctx.loopsManager, "LoopsManager");
      const bridge = requireService(ctx.taskBridge, "TaskBridge");

      // Get loop info to build the merge prompt
      const loops = await manager.listLoops();
      const loop = loops.find((l) => l.id === input.loopId);

      if (!loop) {
        throw new TRPCError({
          code: "NOT_FOUND",
          message: `Loop '${input.loopId}' not found`,
        });
      }

      if (loop.location === "(in-place)") {
        throw new TRPCError({
          code: "BAD_REQUEST",
          message: "Cannot trigger merge for in-place loop (primary)",
        });
      }

      // Build the merge prompt with context about the worktree changes
      const mergePrompt = `Merge worktree loop '${input.loopId}' into main branch.

The worktree is located at: ${loop.location}
Original task: ${loop.prompt || "(no prompt recorded)"}

Instructions:
1. Review the commits in the worktree branch
2. Merge the changes into main branch
3. Resolve any conflicts if present
4. Delete the worktree after successful merge`;

      // Create the task with merge prompt stored in mergeLoopPrompt field
      const taskId = `merge-${input.loopId}-${Date.now()}`;
      const task = ctx.taskRepository.create({
        id: taskId,
        title: `Merge: ${loop.prompt?.slice(0, 50) || input.loopId}`,
        status: "open",
        priority: 1, // High priority for merges
        mergeLoopPrompt: mergePrompt,
      });

      // Auto-execute the task
      const result = bridge.enqueueTask(task);

      if (!result.success) {
        throw new TRPCError({
          code: "INTERNAL_SERVER_ERROR",
          message: result.error || "Failed to enqueue merge task",
        });
      }

      return {
        success: true,
        taskId: task.id,
        queuedTaskId: result.queuedTaskId,
      };
    }),

  /**
   * Get merge button state for a loop
   */
  mergeButtonState: byId.query(async ({ ctx, input }) => {
    const manager = requireService(ctx.loopsManager, "LoopsManager");
    return manager.getMergeButtonState(input.id);
  }),
});

/**
 * Zod schema for graph node position
 */
const nodePositionSchema = z.object({
  x: z.number(),
  y: z.number(),
});

/**
 * Zod schema for hat node data
 */
const hatNodeDataSchema = z.object({
  key: z.string(),
  name: z.string(),
  description: z.string(),
  triggersOn: z.array(z.string()),
  publishes: z.array(z.string()),
  instructions: z.string().optional(),
});

/**
 * Zod schema for graph node
 */
const graphNodeSchema = z.object({
  id: z.string(),
  type: z.string(),
  position: nodePositionSchema,
  data: hatNodeDataSchema,
});

/**
 * Zod schema for graph edge
 */
const graphEdgeSchema = z.object({
  id: z.string(),
  source: z.string(),
  target: z.string(),
  sourceHandle: z.string().optional(),
  targetHandle: z.string().optional(),
  label: z.string().optional(),
});

/**
 * Zod schema for viewport
 */
const viewportSchema = z.object({
  x: z.number(),
  y: z.number(),
  zoom: z.number(),
});

/**
 * Zod schema for complete graph data
 */
const graphDataSchema = z.object({
  nodes: z.array(graphNodeSchema),
  edges: z.array(graphEdgeSchema),
  viewport: viewportSchema,
});

/**
 * Collection router - operations for managing hat collections (visual workflow builder)
 */
export const collectionRouter = router({
  /**
   * List all collections (metadata only, no graph data)
   */
  list: publicProcedure.query(({ ctx }) => {
    return ctx.collectionService.listCollections();
  }),

  /**
   * Get a single collection with full graph data
   */
  get: byId.query(({ ctx, input }) => {
    return requireRecord("Collection", input.id, ctx.collectionService.getCollection(input.id));
  }),

  /**
   * Create a new collection
   */
  create: publicProcedure
    .input(
      z.object({
        name: z.string().min(1),
        description: z.string().optional(),
        graph: graphDataSchema.optional(),
      })
    )
    .mutation(({ ctx, input }) => {
      return ctx.collectionService.createCollection(input);
    }),

  /**
   * Update an existing collection
   */
  update: publicProcedure
    .input(
      z.object({
        id: z.string(),
        name: z.string().min(1).optional(),
        description: z.string().optional(),
        graph: graphDataSchema.optional(),
      })
    )
    .mutation(({ ctx, input }) => {
      const { id, ...updates } = input;
      return requireRecord("Collection", id, ctx.collectionService.updateCollection(id, updates));
    }),

  /**
   * Delete a collection
   */
  delete: byId.mutation(({ ctx, input }) => {
    requireRecord("Collection", input.id, ctx.collectionService.deleteCollection(input.id));
    return { success: true };
  }),

  /**
   * Export a collection to Ralph YAML preset format
   */
  exportYaml: byId.query(({ ctx, input }) => {
    const yaml = requireRecord("Collection", input.id, ctx.collectionService.exportToYaml(input.id));
    return { yaml };
  }),

  /**
   * Import a YAML preset as a new collection
   */
  importYaml: publicProcedure
    .input(
      z.object({
        yaml: z.string(),
        name: z.string().min(1),
        description: z.string().optional(),
      })
    )
    .mutation(({ ctx, input }) => {
      try {
        return ctx.collectionService.importFromYaml(input.yaml, input.name, input.description);
      } catch (error) {
        throw new TRPCError({
          code: "BAD_REQUEST",
          message: `Failed to import YAML: ${error instanceof Error ? error.message : "Unknown error"}`,
        });
      }
    }),
});

/**
 * Config router - operations for reading/writing ralph.yml configuration
 *
 * Security considerations:
 * - Config path is hardcoded to prevent path traversal
 * - YAML parsing is safe (no code execution)
 * - Input validation ensures valid YAML before writing
 */
// Path to configs directory relative to this file (4 levels up to repo root)
const REPO_ROOT = path.resolve(__dirname, "../../../..");
const CONFIG_PATH = path.join(REPO_ROOT, "ralph.yml");

export const configRouter = router({
  /**
   * Get the current ralph.yml configuration
   * Returns both raw YAML string and parsed object
   */
  get: publicProcedure.query(() => {
    const configPath = CONFIG_PATH;

    if (!fs.existsSync(configPath)) {
      throw new TRPCError({
        code: "NOT_FOUND",
        message: "Configuration file not found at ralph.yml",
      });
    }

    const raw = fs.readFileSync(configPath, "utf-8");
    let parsed: Record<string, unknown> = {};

    try {
      parsed = YAML.parse(raw) as Record<string, unknown>;
    } catch (err) {
      console.warn("[Config] Failed to parse ralph.yml:", err);
    }

    return { raw, parsed };
  }),

  /**
   * Update the ralph.yml configuration
   * Validates YAML before writing to prevent corruption
   */
  update: publicProcedure
    .input(
      z.object({
        content: z.string(),
      })
    )
    .mutation(({ input }) => {
      const configPath = CONFIG_PATH;

      // Validate YAML syntax before writing
      try {
        YAML.parse(input.content);
      } catch (error) {
        throw new TRPCError({
          code: "BAD_REQUEST",
          message: `Invalid YAML syntax: ${error instanceof Error ? error.message : "Unknown error"}`,
        });
      }

      // Ensure config directory exists
      const configDir = path.dirname(configPath);
      if (!fs.existsSync(configDir)) {
        fs.mkdirSync(configDir, { recursive: true });
      }

      fs.writeFileSync(configPath, input.content, "utf-8");

      // Return the updated config
      const parsed = YAML.parse(input.content) as Record<string, unknown>;
      return { success: true, parsed };
    }),
});

/**
 * Preset type for the presets.list endpoint
 */
export interface Preset {
  id: string;
  name: string;
  source: "builtin" | "directory" | "collection";
  description?: string;
  path?: string;
}

/**
 * Read YAML presets from a directory
 * @param dir - Directory to scan for .yml files
 * @param source - Source type for the presets
 * @param includePath - Whether to include the file path in the preset
 */
export function readPresetsFromDir(
  dir: string,
  source: "builtin" | "directory",
  includePath: boolean
): Preset[] {
  if (!fs.existsSync(dir)) {
    return [];
  }

  return fs
    .readdirSync(dir)
    .filter((f) => f.endsWith(".yml"))
    .map((file) => {
      const name = path.basename(file, ".yml");
      const filePath = path.join(dir, file);
      let description = "";

      try {
        const content = fs.readFileSync(filePath, "utf-8");
        const parsed = YAML.parse(content) as Record<string, unknown>;
        if (parsed && typeof parsed.description === "string") {
          description = parsed.description;
        }
      } catch (err) {
        console.warn(`[Presets] Failed to parse preset file ${file}:`, err);
      }

      return {
        id: `${source}:${name}`,
        name,
        source,
        description,
        ...(includePath && { path: filePath }),
      };
    });
}

// Path to builtin presets - shared directory at repo root
const BUILTIN_PRESETS_DIR = path.resolve(__dirname, "../../../../presets");

export function getBuiltinPresets(): Preset[] {
  return readPresetsFromDir(BUILTIN_PRESETS_DIR, "builtin", false);
}

export function getDirectoryPresets(): Preset[] {
  const hatsDir = path.resolve(process.cwd(), ".ralph/hats");
  return readPresetsFromDir(hatsDir, "directory", true);
}

/**
 * Presets router - operations for listing available presets
 */
export const presetsRouter = router({
  /**
   * List all presets from all sources: builtin, directory, and collections
   */
  list: publicProcedure.query(({ ctx }) => {
    const builtinPresets = getBuiltinPresets();
    const directoryPresets = getDirectoryPresets();

    // Get collections from database and convert to presets
    const collections = ctx.collectionService.listCollections();
    const collectionPresets: Preset[] = collections.map((c) => ({
      id: c.id,
      name: c.name,
      source: "collection" as const,
      description: c.description ?? undefined,
    }));

    // Return in order: builtin, directory, collection
    return [...builtinPresets, ...directoryPresets, ...collectionPresets];
  }),
});

/**
 * Main app router combining all sub-routers
 */
export const appRouter = router({
  task: taskRouter,
  hat: hatRouter,
  loops: loopsRouter,
  collection: collectionRouter,
  presets: presetsRouter,
  config: configRouter,
  planning: router({
    /**
     * List all planning sessions.
     */
    list: publicProcedure.query(async ({ ctx }) => {
      const planning = requireService(ctx.planningService, "PlanningService");
      return planning.listSessions();
    }),

    /**
     * Get a specific planning session with conversation history.
     */
    get: byId.query(async ({ input, ctx }) => {
      const planning = requireService(ctx.planningService, "PlanningService");
      return planning.getSession(input.id);
    }),

    /**
     * Start a new planning session.
     */
    start: publicProcedure
      .input(z.object({ prompt: z.string().min(1) }))
      .mutation(async ({ input, ctx }) => {
        const planning = requireService(ctx.planningService, "PlanningService");
        return planning.startSession(input.prompt);
      }),

    /**
     * Submit a user response to a planning session.
     */
    respond: publicProcedure
      .input(
        z.object({
          sessionId: z.string(),
          promptId: z.string(),
          response: z.string(),
        })
      )
      .mutation(async ({ input, ctx }) => {
        const planning = requireService(ctx.planningService, "PlanningService");
        await planning.submitResponse(input.sessionId, input.promptId, input.response);
        return { success: true };
      }),

    /**
     * Resume a paused planning session.
     */
    resume: byId.mutation(async ({ input, ctx }) => {
      const planning = requireService(ctx.planningService, "PlanningService");
      await planning.resumeSession(input.id);
      return { success: true };
    }),

    /**
     * Delete a planning session.
     */
    delete: byId.mutation(async ({ input, ctx }) => {
      const planning = requireService(ctx.planningService, "PlanningService");
      await planning.deleteSession(input.id);
      return { success: true };
    }),

    /**
     * Get artifact content for a planning session.
     */
    getArtifact: publicProcedure
      .input(z.object({ sessionId: z.string(), filename: z.string() }))
      .query(async ({ input, ctx }) => {
        const planning = requireService(ctx.planningService, "PlanningService");
        try {
          return await planning.getArtifact(input.sessionId, input.filename);
        } catch (error) {
          throw new TRPCError({
            code: "NOT_FOUND",
            message:
              error instanceof Error ? error.message : "Artifact not found",
          });
        }
      }),
  }),
});

export type AppRouter = typeof appRouter;
