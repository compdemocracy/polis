/* global __dirname */
/**
 * The report page asks the server whether the signed-in account may start
 * Polis 2 work, and follows one of four states. Tokens here are made-up
 * strings; nothing is decoded.
 */
import fs from 'fs';
import path from 'path';
import { renderHook, waitFor } from '@testing-library/react';
import { reportClientFetch } from './clientErrors';
import {
  POLIS2_LOADING,
  POLIS2_NO,
  POLIS2_UNKNOWN,
  POLIS2_UNKNOWN_TEXT,
  POLIS2_YES,
  fetchPolis2Access,
  usePolis2Access,
} from './polis2Access';

jest.mock('./clientErrors', () => ({ reportClientFetch: jest.fn() }));

const answer = (status, text) =>
  jest.fn(() => Promise.resolve({ status, text: () => Promise.resolve(text) }));

describe('the four states', () => {
  it('exports the states and the line by their fixed values', () => {
    expect([POLIS2_LOADING, POLIS2_YES, POLIS2_NO, POLIS2_UNKNOWN]).toEqual([
      'loading',
      'yes',
      'no',
      'unknown',
    ]);
    expect(POLIS2_UNKNOWN_TEXT).toBe(
      'Polis 2 access could not be checked. Reload the page to try again.'
    );
  });
});

describe('fetchPolis2Access', () => {
  it('answers no without a request when there is no token', async () => {
    const fetchImpl = answer(200, '{"delphi_entitled":true}');
    await expect(fetchPolis2Access(undefined, fetchImpl)).resolves.toBe(POLIS2_NO);
    await expect(fetchPolis2Access(null, fetchImpl)).resolves.toBe(POLIS2_NO);
    await expect(fetchPolis2Access('', fetchImpl)).resolves.toBe(POLIS2_NO);
    expect(fetchImpl).not.toHaveBeenCalled();
  });

  it('asks GET /api/v3/delphi/me with the bearer token', async () => {
    const fetchImpl = answer(200, '{"delphi_entitled":true}');
    await fetchPolis2Access('made-up-token-a', fetchImpl);
    expect(fetchImpl).toHaveBeenCalledTimes(1);
    const [url, options] = fetchImpl.mock.calls[0];
    expect(url).toMatch(/\/api\/v3\/delphi\/me$/);
    expect(options.method).toBe('GET');
    expect(options.headers.Authorization).toBe('Bearer made-up-token-a');
  });

  it('is yes on 200 with delphi_entitled true', async () => {
    await expect(
      fetchPolis2Access('made-up-token', answer(200, '{"delphi_entitled":true}'))
    ).resolves.toBe(POLIS2_YES);
  });

  it('is no on 200 with delphi_entitled false', async () => {
    await expect(
      fetchPolis2Access('made-up-token', answer(200, '{"delphi_entitled":false}'))
    ).resolves.toBe(POLIS2_NO);
  });

  it('is no on 401', async () => {
    await expect(
      fetchPolis2Access('made-up-token', answer(401, '{"error":"polis_err_auth"}'))
    ).resolves.toBe(POLIS2_NO);
  });

  it.each([403, 404, 500, 502, 204])('is unknown on status %i', async (status) => {
    await expect(
      fetchPolis2Access('made-up-token', answer(status, '{"delphi_entitled":true}'))
    ).resolves.toBe(POLIS2_UNKNOWN);
  });

  it('is unknown, and reports it, when the body is not JSON', async () => {
    await expect(
      fetchPolis2Access('made-up-token', answer(200, '<html>not json</html>'))
    ).resolves.toBe(POLIS2_UNKNOWN);
    expect(reportClientFetch).toHaveBeenCalledTimes(1);
    expect(reportClientFetch.mock.calls[0][1]).toBe('/api/v3/delphi/me');
  });

  it.each([
    ['the field is missing', '{}'],
    ['the field is a string', '{"delphi_entitled":"true"}'],
    ['the field is a number', '{"delphi_entitled":0}'],
    ['the field is null', '{"delphi_entitled":null}'],
    ['the body is null', 'null'],
    ['the body is empty', ''],
  ])('is unknown when %s', async (_label, text) => {
    await expect(fetchPolis2Access('made-up-token', answer(200, text))).resolves.toBe(
      POLIS2_UNKNOWN
    );
  });

  it('is unknown on a network error', async () => {
    const fetchImpl = jest.fn(() => Promise.reject(new TypeError('Failed to fetch')));
    await expect(fetchPolis2Access('made-up-token', fetchImpl)).resolves.toBe(
      POLIS2_UNKNOWN
    );
  });

  it('is unknown, and aborts the request, after 10 s', async () => {
    jest.useFakeTimers();
    try {
      let signal;
      const fetchImpl = jest.fn((_url, options) => {
        signal = options.signal;
        return new Promise(() => {});
      });
      const pending = fetchPolis2Access('made-up-token', fetchImpl);
      jest.advanceTimersByTime(9999);
      expect(signal.aborted).toBe(false);
      jest.advanceTimersByTime(1);
      await expect(pending).resolves.toBe(POLIS2_UNKNOWN);
      expect(signal.aborted).toBe(true);
    } finally {
      jest.useRealTimers();
    }
  });
});

describe('usePolis2Access', () => {
  beforeEach(() => {
    fetch.resetMocks();
  });

  it('is no at once, with no request, when there is no token', () => {
    const { result } = renderHook(() => usePolis2Access(undefined));
    expect(result.current).toBe(POLIS2_NO);
    expect(fetch).not.toHaveBeenCalled();
  });

  it('is loading until the answer is in, then follows it', async () => {
    fetch.mockResponseOnce(JSON.stringify({ delphi_entitled: true }));
    const { result } = renderHook(() => usePolis2Access('made-up-token-hook-yes'));
    expect(result.current).toBe(POLIS2_LOADING);
    await waitFor(() => expect(result.current).toBe(POLIS2_YES));
  });

  it('asks once per token per page load, across remounts', async () => {
    fetch.mockResponse(JSON.stringify({ delphi_entitled: false }));
    const first = renderHook(() => usePolis2Access('made-up-token-hook-once'));
    await waitFor(() => expect(first.result.current).toBe(POLIS2_NO));
    first.unmount();
    const second = renderHook(() => usePolis2Access('made-up-token-hook-once'));
    await waitFor(() => expect(second.result.current).toBe(POLIS2_NO));
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it('asks again when the token changes, and is no on sign-out', async () => {
    fetch.mockResponse(JSON.stringify({ delphi_entitled: true }));
    const { result, rerender } = renderHook(({ token }) => usePolis2Access(token), {
      initialProps: { token: 'made-up-token-hook-first' },
    });
    await waitFor(() => expect(result.current).toBe(POLIS2_YES));
    rerender({ token: 'made-up-token-hook-second' });
    // The first token's answer is never shown for the second.
    expect(result.current).toBe(POLIS2_LOADING);
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(result.current).toBe(POLIS2_YES));
    rerender({ token: undefined });
    expect(result.current).toBe(POLIS2_NO);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('is unknown when the request fails', async () => {
    fetch.mockRejectOnce(new TypeError('Failed to fetch'));
    const { result } = renderHook(() => usePolis2Access('made-up-token-hook-fail'));
    await waitFor(() => expect(result.current).toBe(POLIS2_UNKNOWN));
  });
});

describe('the helper never reads the answer from the token', () => {
  const source = fs.readFileSync(path.join(__dirname, 'polis2Access.js'), 'utf8');

  it('never imports jwt-decode', () => {
    expect(source).not.toMatch(/jwt-decode|jwtDecode/);
  });

  it('never names the claim', () => {
    expect(source).not.toMatch(/delphi_enabled/);
  });

  it('never keeps the answer in browser storage', () => {
    expect(source).not.toMatch(/localStorage|sessionStorage/);
  });
});
