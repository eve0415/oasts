// Test helpers for treating a stream decoder's iterator as an untyped caller does, without casts.

declare global {
  interface ArrayConstructor {
    // Lib ES2023 does not declare `Array.fromAsync`; this is the form the tests call, which takes any object, iterable or not, and reads one that is not async or sync iterable as an array-like.
    fromAsync(items: object): Promise<unknown[]>;
  }
}

export function isAsyncIterable(value: object): value is AsyncIterable<unknown> {
  return Symbol.asyncIterator in value;
}

export function isAsyncDisposable(value: object): value is AsyncDisposable {
  return Symbol.asyncDispose in value;
}
