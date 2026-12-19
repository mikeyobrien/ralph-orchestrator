/**
 * TaskStatusBar Component
 *
 * Displays task status with an optional loop badge.
 * - Status badge with color-coded indicator based on task status
 * - Optional loop badge (clickable, links to loop detail page)
 */

import { useNavigate } from "react-router-dom";
import { LoopBadge, type LoopStatus } from "./LoopBadge";
import { cn } from "@/lib/utils";
import { TaskStatusBadge, type TaskStatus } from "./TaskStatusBadge";

export type { TaskStatus } from "./TaskStatusBadge";

export interface TaskStatusBarProps {
  /** The task status to display */
  status: TaskStatus;
  /** Optional loop ID for the loop badge */
  loopId?: string;
  /** Optional loop status for the loop badge */
  loopStatus?: LoopStatus | string;
  /** Additional CSS classes */
  className?: string;
}

export function TaskStatusBar({
  status,
  loopId,
  loopStatus,
  className,
}: TaskStatusBarProps) {
  const navigate = useNavigate();

  const handleLoopClick = () => {
    if (loopId) {
      navigate(`/loops/${loopId}`);
    }
  };

  return (
    <div className={cn("flex items-center gap-2", className)}>
      <TaskStatusBadge status={status} className="badge" />
      {loopId && loopStatus && (
        <LoopBadge
          status={loopStatus}
          onClick={handleLoopClick}
          showPrefix={true}
        />
      )}
    </div>
  );
}
