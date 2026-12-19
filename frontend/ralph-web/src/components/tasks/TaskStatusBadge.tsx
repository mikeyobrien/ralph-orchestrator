import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import { Loader2, Check, XCircle, Circle, CheckCircle2, Clock } from "lucide-react";

export type TaskStatus = "open" | "pending" | "running" | "completed" | "failed" | "closed";

interface StatusConfig {
  label: string;
  icon: typeof Loader2;
  variant: "default" | "secondary" | "destructive" | "outline";
  iconClass?: string;
  badgeClass?: string;
}

const STATUS_MAP: Record<TaskStatus, StatusConfig> = {
  open: {
    label: "Open",
    icon: Circle,
    variant: "secondary",
  },
  pending: {
    label: "Pending",
    icon: Clock,
    variant: "outline",
    iconClass: "text-yellow-500",
  },
  running: {
    label: "Running",
    icon: Loader2,
    variant: "outline",
    iconClass: "animate-spin",
    badgeClass: "bg-blue-500/10 border-blue-500/20 text-blue-400",
  },
  completed: {
    label: "Completed",
    icon: CheckCircle2,
    variant: "outline",
    badgeClass: "bg-green-500/10 border-green-500/20 text-green-400",
  },
  failed: {
    label: "Failed",
    icon: XCircle,
    variant: "destructive",
  },
  closed: {
    label: "Closed",
    icon: Check,
    variant: "secondary",
  },
};

interface TaskStatusBadgeProps {
  status: TaskStatus;
  className?: string;
}

export function TaskStatusBadge({ status, className }: TaskStatusBadgeProps) {
  const config = STATUS_MAP[status];
  const StatusIcon = config.icon;
  return (
    <Badge
      variant={config.variant}
      className={cn(className, "gap-1", config.badgeClass)}
    >
      <StatusIcon
        className={cn("h-3 w-3", config.iconClass)}
        aria-hidden="true"
      />
      <span>{config.label}</span>
    </Badge>
  );
}
