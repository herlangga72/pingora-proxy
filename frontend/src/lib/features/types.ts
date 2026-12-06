import type { Component } from 'svelte';

export interface FeatureContext {
  routes: Record<string, unknown>;
  certs: unknown[];
  users: unknown[];
  nodes: unknown[];
  wgPeers: unknown[];
  unregisteredPeers: unknown[];
  dockerTarget: string;
  terminalTarget: string;
  stats: {
    rssMb: number;
    heapMb: number;
    activeConns: number;
    totalReqs: number;
    uptimeSecs: number;
    upstreams: Record<string, unknown>;
  };
  upstreams: Record<string, unknown>;
  toast: (msg: string) => void;
  openNodeTool: (tool: string, target: string) => void;
}

export interface FeatureModule {
  id: string;
  label: string;
  title: string;
  component: Component<any>;
  getCount?: (ctx: FeatureContext) => number | null;
  getProps: (ctx: FeatureContext) => Record<string, unknown>;
}
