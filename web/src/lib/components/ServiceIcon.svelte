<script lang="ts">
  import { ArrowRightLeft, Cpu, File, Folder, Globe, HardDrive, HeartPulse, Network, ShieldCheck, Server, SquareTerminal } from "@lucide/svelte";
  import type { ServiceType } from "../types";
  let { type, size = 16 }: { type: ServiceType | null; size?: number } = $props();
  const icons = {
    system: Server,
    process: Cpu,
    filesystem: HardDrive,
    directory: Folder,
    file: File,
    fifo: ArrowRightLeft,
    host: Globe,
    program: SquareTerminal,
    net: Network,
    checkin: HeartPulse,
    platform: ShieldCheck,
  } as const;
  const Icon = $derived(type ? icons[type] : Server);
</script>

<Icon {size} strokeWidth={1.75} />
