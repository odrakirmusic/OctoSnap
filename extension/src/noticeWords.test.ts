// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from 'vitest';

import { type Lost, failureWords, undeliveredWords } from './noticeWords.js';

describe('what a failed capture says', () => {
    it('says a picture that had no room was not saved, since the user saw it taken', () => {
        expect(failureWords('screenshot', { kind: 'full' }, true)).toEqual({
            title: 'The screenshot was not saved',
            body: 'There is no space left on the disk.',
        });
    });

    it('says the same of a write that failed for a reason with no words of its own here', () => {
        // What Gio makes of a used-up quota and of a disk that fails.
        for (const why of ['Disk quota exceeded', 'Input/output error']) {
            expect(failureWords('screenshot', { kind: 'other', message: why }, true)).toEqual({
                title: 'The screenshot was not saved',
                body: `${why}.`,
            });
        }
    });

    it('says one that failed before its pixels were read was not taken', () => {
        const why = 'Notes did not take the focus, so it cannot be captured';
        expect(failureWords('screenshot', { kind: 'other', message: why })).toEqual({
            title: 'The screenshot was not taken',
            body: `${why}.`,
        });
    });

    it('makes a sentence of a message, once', () => {
        expect(failureWords('text', { kind: 'other', message: 'the area is on no monitor' }).body).toBe(
            'The area is on no monitor.',
        );
        expect(failureWords('text', { kind: 'other', message: 'It broke. ' }).body).toBe('It broke.');
    });

    it('has a title and a reason for everything that can be lost', () => {
        const all: Lost[] = ['screenshot', 'text', 'recording', 'scrolling'];
        const words = all.flatMap(lost => [
            ...(['full', 'denied', 'missing'] as const).map(kind => failureWords(lost, { kind }, true)),
            undeliveredWords(lost),
        ]);
        for (const { title, body } of words) {
            expect(title).toMatch(/^[A-Z].*[a-z]$/);
            expect(body).toMatch(/^[A-Z].*\.$/);
        }
    });

    it('does not call a capture lost that is on disk and only waits for the app', () => {
        expect(undeliveredWords('screenshot').body).toContain('is kept');
        expect(undeliveredWords('recording').title).toBe('The recording did not start');
    });
});
