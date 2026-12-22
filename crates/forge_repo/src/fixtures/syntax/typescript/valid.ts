interface User {
  id: number;
  name?: string;
}

export const first = <T,>(items: T[]): T | undefined => items[0];
