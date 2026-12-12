import type { FeatureModule } from './types';
import routes from './routes/index';
import certs from './certs/index';
import nodes from './nodes/index';
import wireguard from './wireguard/index';
import docker from './docker/index';
import terminal from './terminal/index';
import users from './users/index';
import system from './system/index';
import s3cache from './s3cache/index';

// Feature registry hook: add new feature modules here.
export const features: FeatureModule[] = [
  routes,
  certs,
  nodes,
  wireguard,
  docker,
  terminal,
  users,
  system,
  s3cache
];

export function getFeature(id: string): FeatureModule {
  return features.find((f) => f.id === id) ?? features[0];
}
