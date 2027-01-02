# Changelog

What changed in each release of LumenCtrl for Linux, newest first. Every release on the [Releases page](https://github.com/VoidedKN0X/LumenCtrl-Linux/releases) has the same notes, with the download and its SHA-256.

This file follows the release list in the app's AppStream metadata (`data/com.vknxworks.LumenCtrl.metainfo.xml`), which is what GNOME Software shows.

## v1.0.30 (2027-01-02)

**Fixed**

- With the phone on its side and the keyboard open there is only a low strip left for the app. The field you type in now stays in sight there in more cases, also with very large text
- Editor, collage and export: a finger that goes up or down over a slider now scrolls the page. Before, it also changed the value. In the editor it also left a step to undo
- Quality of an export: a number that can't be is now marked, and the app says what it can be. Before, the old number was kept without a word
- A number you typed is also saved when you close the page right after
- A finger that goes up or down over a number field scrolls the page and leaves the number alone. A tap on the field opens the on-screen keyboard
- A newer library for the connection with the phone's keyring, where the app keeps its keys

Tested on a PC with the phone's system and made-up pictures and videos: videos of every kind exported, also turned ones; the sliders, the quality typed in; 400 starts with and without a PIN. On a Fairphone 6: the update from 1.0.29 with a PIN, a wrong and the right PIN, five starts while locked. Not tried: raw files of a camera.

## v1.0.29 (2027-01-01)

**One is one.** "1 photo", "1 layer", "1 spot" and "1 device found" instead of the plural, in all four languages.

**Numbers and words as you write them.** In German, French and Dutch the values of the sliders, the shutter time, the aperture, sizes and the speed of a video have a comma, and the word "stops" is translated.

Seen on a PC with the phone's system: 34 pages in German and French on a screen of 360 points, also with larger text; starting with the app lock's file cut short, missing and damaged: LumenCtrl stayed locked; 400 starts, half of them on one processor core and half of them with the app lock on. On a Fairphone 6: the update from the version before with a PIN, a wrong and the right PIN, and five locked starts. Not seen on the phone itself: the editor.

## v1.0.28 (2026-12-31)

**Fixed:** **The export quality in Settings keeps its value when what you type is no number from 50 to 100.** Before, a wrong or emptied number became 50 without a word.

- Small H.264 films of a kind many websites use: jumping in them gave an error on the phone's video chip. LumenCtrl now uses its software decoder for them.
- A file read at the very moment it is saved for the first time no longer counts as damaged.

Tested on a PC with the phone's system: words, an emptied field, numbers outside the range and a right one; a photo brought in and kept byte for byte; a missing and a damaged lock file. On a Fairphone 6: the update from 1.0.27 with a PIN, a wrong and the right PIN, the lock after a minute away, and a small H.264 film and an HEVC film played, cut and saved, both pieces opened. Not tried: films from other phones.

## v1.0.27 (2026-12-31)

**Fixed:** videos in the editor, and saving files.

- **Black bars:** a film held upright no longer gets black bars around a smaller picture.
- **Sound:** a film with PCM or Vorbis sound was saved without its sound. The sound is now converted, and if a part of it can't be kept, the app says so.
- **Size:** a saved film keeps its real size, 1920 x 1080 instead of 1920 x 1072.
- **Films that got stuck on the Fairphone 6:** after a jump, the phone's video chip gets stuck or shows nothing more with films of some sizes and formats, for example 640 x 480, 4K HEVC and VP9. The processor now reads those. If another film gets stuck, the app switches over by itself. A 4K film could also stay empty in the editor and not play; now it plays.
- **Closing by itself:** after a window to save a file, the app could now and then close by itself. That is fixed.

Tested on a Fairphone 6 with made-up films: opening, playing, the strip and saving a piece with H.264 (640 x 352 and 4K), HEVC (720p and 4K) and VP9 (720p); an upright film; PCM and Vorbis sound, with the saved films played again; and the update from 1.0.26 with a PIN. Saving a file was tested on a PC with the phone's system. Not tried: a film from the phone's own camera, and listening to the sound.

## v1.0.26 (2026-12-31)

**Fixed: choosing photos after turning the phone back upright.** With large text (from 1.5 times), the page stayed wider than the screen after the phone had been on its side, and the trash button and others were out of sight. The page now fits again.

Checked on a PC with the phone's system and made-up data: 34 pages turned on their side and back, in German at twice the text size, on screens of 405 and 360 points. On a Fairphone 6: updated from the last version with an app PIN, a wrong and the right PIN, five starts. Not tried: turning the phone itself.

## v1.0.25 (2026-12-30)

**Fixed: "Forgot PIN?" asks the keyring first.** When the keyring's password question was closed or not answered, your library and edits were already deleted although the app lock stayed on. Now nothing is erased until the keyring is open.

**Better: narrow screens.** On the camera import page the note under "Import" is centred and keeps off the edges, and the German name of the text tool fits.

Tested on a Fairphone 6: updating over 1.0.24 with an app PIN, a wrong and a right PIN, and five starts from the lock page. "Forgot PIN?" with the keyring's question closed, unanswered and answered late was tested on a PC with the phone's system. Not tried: turning the phone itself and a real finger on the screen.

## v1.0.24 (2026-12-30)

**Fixed: long lines in menus**, such as the name of an album, are no longer cut off at the edge of the screen with large text: the letters get smaller, and a very long line ends in "…".

**Fixed: with the phone on its side and large text** the camera import page can be scrolled to its photos, and the tabs of the editor's masks stay on the screen.

**Better:** the hints in search fields and other text fields fit on a narrow screen and at a large text size.

Tested on a Fairphone 6 (postmarketOS with Phosh): updating over 1.0.23 with an app PIN set, a wrong and the right PIN, five starts from the lock page, large text, and the camera import page with a folder in place of a camera. On a PC with the same system: every page upright and on its side at normal and large text size, 200 starts, 100 of them locked, and the keyring services gnome-keyring and oo7. Not tried: a real camera, turning the phone itself, and a real finger on the screen.

## v1.0.23 (2026-12-30)

**Fixed:** a PIN typed while the phone asks for the keyring's password now says "Waiting for the keyring", and LumenCtrl opens by itself after the answer.

**Better with large text:** the names in the editors' tool bars get smaller letters, so they fit.

**Fixed:** the info about a photo scrolls too when the finger starts on its text.

Checked on a PC with the phone's system and made-up data: the keyring's password asked and answered late, also with a PIN typed in the meantime; the pages in German with large text and long names; 400 starts one after another, half of them with the app lock on and half on one processor core. On a Fairphone 6: updated from the last version with an app PIN, a wrong and the right PIN, five starts. Not tried: a real finger on the screen.

## v1.0.22 (2026-12-30)

With the phone on its side, the page for your PIN goes back to its top after a wrong PIN, so you see "Wrong PIN" or how long to wait. Before, that text stayed out of sight when you had scrolled down to the lower digits. Pictures of more than 110 megapixels are left out, because opening one could fill the phone's memory; the limit was 120 before. Checked on a Fairphone 6 with made-up data and a test build of the same code: updated from 1.0.21 with a PIN, a wrong PIN refused, PIN changed, after a restart the old one is refused and the new one opens. On a PC with the phone's system: the lock page on its side at two text sizes with wrong PINs, the wait and the right PIN, a far too large picture and damaged ones beside ordinary ones, which still show, and 100 starts with and without a PIN. Not tried: turning the phone itself, a real finger.

## v1.0.21 (2026-12-30)

**Changed:** "Forgot PIN?" on the lock screen asks for your phone's password before it deletes anything. A wrong password, or closing the question, deletes nothing.

**New:** LumenCtrl says which package is missing: when you save as HEIC or AVIF, open a HEIC or AVIF photo or an older video format, or connect a camera. The README lists these optional packages. They don't come with LumenCtrl.

**Fixed:** with large text, the collage page keeps its title and "Save" whole, and other titles and labels are no longer cut off.

**Fixed:** with large text, the last buttons in the photo editor's Blur, Text and Masks tools and in the video editor are no longer cut off; they go to the next line. A camera with a very long name no longer pushes buttons off the screen.

**Fixed:** with a keyboard, Enter on the PIN page always gives the PIN.

**Changed:** LumenCtrl no longer offers itself for JPEG XL photos or opens them, and says so. A damaged one could keep the phone busy until LumenCtrl was closed.

The green accent colour is now called Mint. The colour itself is the same.

Checked on a PC with the phone's system and made-up photos: "Forgot PIN?" with a wrong password, closed and confirmed; the app lock before and after a change of keyring service; every page in German and French with large text and with long names; a damaged JPEG XL picture, an SVG drawing and ordinary JPEG, PNG and WebP photos; 400 starts one after another, half of them with the app lock on and half on one processor core. On a Fairphone 6: updated over 1.0.20 with an app PIN, and "Forgot PIN?" refused and confirmed with a stand-in for the phone's question. Not tried: a real camera over USB, the phone's own password question with a real password, and a real finger on the screen.

## v1.0.20 (2026-12-29)

**Fixed: in the photo editor, a drag to the right with a finger moves what you are editing.** Until now a finger that moved to the right took the whole page along, back to the photos: you couldn't pull in the left side of a crop, drag a point of the curve to the right, or move a mask, a text or a zoomed picture that way. Now they follow the finger. A swipe that starts at the left edge of the screen still goes back, and so does a swipe over a picture that isn't zoomed and has nothing to move. Tested on a PC with the phone's system, a finger on its screen and made-up photos: both sides of the crop, the curve, a mask, a text, drawing, zooming with two fingers, and the swipe back, the crop, the curve and zooming also in very large text. On a Fairphone 6, with a pointer: the update from 1.0.19 with a PIN, the crop, the curve, and the edit kept. Not tried: a real finger on the phone.

## v1.0.19 (2026-12-29)

**Fixed: holding a photo that is only half in sight selects it.** Until now a hold on a photo in the lowest or the top row could move the list and open the photo when you let go. What you type stays in sight with the phone on its side and the keyboard open, and so does the PIN page. A long album menu scrolls to its last line, so "New album…" can be reached with many albums. The export page fits again after a turn of the screen, and nothing breaks when the keyboard leaves only a narrow strip of the window. Tested on a PC with the phone's system, with made-up photos: all of this at normal and twice the text size, and 100 starts in a row. On a Fairphone 6: the update from 1.0.18 with a PIN, holding a half-visible photo in the old and the new version, a new album from the selection, and opening a photo. Not tried: a real finger, and turning the phone itself.

## v1.0.18 (2026-12-28)

**Fixed: the library stays where you are when you remove photos, and with the phone on its side you see photos and controls together.** Removing photos made the list jump back to the top each time. Sideways, a photo, a video or a collage now stands beside its controls, a turn of the screen keeps the slider you hold, and the big title makes room in the library. At twice the text size the bar with "Import", the camera and the settings was below the screen; it's there again. When you rate a photo so that it no longer fits the filter, only that photo goes from the grid. The message about a USB camera shows its button "Open" whole in large text. The app lock's PIN is kept more carefully: when the storage is full or the phone's keyring doesn't take a new PIN, LumenCtrl says so and your old PIN keeps working, and your PIN stays when the keyring service, gnome-keyring, is replaced by its successor oo7. A rare case in which the app wouldn't have opened is gone; it was found in another Ctrl app and never seen in LumenCtrl. Tested on a PC with the phone's system, with made-up photos: all of this, and 100 starts in a row. On a Fairphone 6: the update from 1.0.17 with a PIN, removing photos, and large text. Not tried: a real camera, a real finger, and turning the phone itself.

## v1.0.17 (2026-12-27)

**Better:** With very large text the pages of LumenCtrl are no longer wider than the screen: buttons keep their whole words, the layouts of a collage scroll sideways like its shapes, the frame rates of a video go on a second line, and "Import" is readable again when you import from a camera.

When the app locks while you are changing your PIN and a finger opens it again, the current PIN is asked first once more; before, a new PIN could be set without it. When you turn on "Unlock with fingerprint" and leave Settings before you touch the reader, the question for your finger ends; before, it went on, and a later touch still turned it on. The delete key of the PIN page has a name for screen readers.

Checked on a PC with the phone's system: the pages at three text sizes in four languages, the lock while the PIN is being changed, and the fingerprint with a stand-in reader. Checked on a Fairphone 6: the update keeps your PIN; the old PIN, a wrong one, changing the PIN, and the lock page in large text. Not tried: a real finger, a screen reader.

## v1.0.16 (2026-12-26)

Fingerprint:

- Turning on "Unlock with fingerprint" asks for your PIN first now, so that nobody else can add a finger as a way in.
- When a fingerprint is added to or removed from the phone, only your PIN opens LumenCtrl until you turn fingerprint unlock on again. If you had it on already, LumenCtrl asks for your PIN once after this update and notes the fingers of that moment.
- The fingerprint reader is given back when you leave LumenCtrl, and the question comes back by itself when you return. A finger that comes too late opens nothing.

The app lock stays on when it comes on while you are turning it off, or while your PIN is being checked.

What can't be saved (a setting, an edit, an album) is said, once, and not over the lock.

A photo that can't be deleted completely stays in the library, so that you can try again (found by reading).

The page that asks for your PIN in Settings has a back button now, and leaving it changes nothing.

"Lock again" in Settings shows the whole choice under its title.

Tried on a Fairphone 6 and on a PC with the phone's system, with made-up photos and a stand-in fingerprint reader. Not tried: a real finger, and what the phone's own lock screen does with the reader.

## v1.0.15 (2026-12-25)

The keys of the PIN page stay in place while its text changes; at large text, taps could miss. New: short vibrations on tabs, switches and PIN keys, and a firmer one for a wrong PIN, in the same places as on Android. They follow the phone's own feedback setting. Opening a video waits for the phone's sound output no longer than its first frame, and the video editor never waits for the sound service. The library isn't exported while its list of LUTs can't be read (going by the code). Fingerprint not tried.

## v1.0.14 (2026-12-25)

Opening and closing a photo whose saved edit or versions were damaged deleted the masks and removal patches they used (seen in 1.0.13 with made-up photos). They now stay, with a copy of the damaged file, and only what no edit or version uses is cleared away. Music copies of videos follow the same rule, but that was only tested automatically. Importing from a camera: before each photo LumenCtrl checks that it is still the one that was listed, and a download that isn't complete doesn't count; this wasn't tried with a real camera. The slideshow waits while LumenCtrl isn't in front of you. A wait after wrong PINs that has run out no longer begins again at the next start, and a keyring that doesn't answer isn't counted as a wrong PIN. The keys on the PIN page stay in place while the text above them changes. Security: while the app is locked, open menus and windows are hidden too. Not tried: the fingerprint.

## v1.0.13 (2026-12-24)

**New:** protect your library export with a password. The file is encrypted and opens only in LumenCtrl, on Linux and on Android. An ordinary ZIP is still possible.

## v1.0.12 (2026-12-23)

A video export only appears when it is complete. The camera import page and the export sheet fit with large text, and the back arrow in the slideshow is visible in the light theme. "Forgot PIN?" deletes your data first and takes the app lock off last; if it is interrupted, LumenCtrl finishes it at the next start.

## v1.0.11 (2026-12-22)

Cancel works again while a video is being exported, a video that can't be played or takes long says so in the right words, and the names of the steps in the history and the limits on masks and spots are translated.

## v1.0.10 (2026-12-22)

When something goes wrong with a file or the system, LumenCtrl says so in plain words in every language, without technical error numbers.

## v1.0.9 (2026-12-22)

The settings backup now also keeps your choice of video frame rate (30 fps or same as source), and shows it among the changes before you import a file.

## v1.0.8 (2026-12-22)

**New:** Video export can keep the clip's own frame rate (up to 60 frames a second) instead of 30: choose "Same as source" in the export sheet. Messages at the bottom now sit above the bar and its Import button instead of covering them, and wrap. In German the video export sheet no longer runs off the screen.

## v1.0.7 (2026-12-18)

The app lock is harder to get around: the PIN is also tied to a secret in the phone's keyring, the lock stays on when its settings file is removed, the app locks when the phone's screen locks. PINs of 10 to 12 digits fit on the lock screen. Messages appear above the tab bar. No more crash when a camera is unplugged while its import page is open.

## v1.0.6 (2026-12-16)

In French the export sheet no longer cuts "Save to gallery" short (Share shows its icon alone when both do not fit), and the Offline badge stays on one line.

## v1.0.5 (2026-12-16)

Final review on a real phone: layout and text fixes (labels no longer cut off, in all four languages), lower idle CPU use where found, and screenshots for GNOME Software. Details in the commits.

## v1.0.4 (2026-12-15)

The bottom bars sit lower, 12 px above the bottom edge, matching every Ctrl app; lists moved along.

## v1.0.3 (2026-12-15)

Fixes from a security review and testing on a real phone: the app lock checks one PIN at a time (also for Enter on a keyboard), plus app-specific fixes listed in the commits.

## v1.0.2 (2026-12-15)

Full review: memory leaks fixed, lower idle battery use, smoother scrolling with the Android blur, text grows with the system text size, no keyboard popping up on page open, a "Run in the background" switch where the app can run in the background, translations and dates in your language, and many smaller look and stability fixes.

## v1.0.1 (2026-12-14)

The Ctrl Tonal look of the Android app: colours from one tone (colour from the system accent by default), floating tab bar, new cards, switches and top bars, new app icon, system fonts. See-through pill bars and filled rounded controls as in Android 0.12; the Dutch Import button fits the bar.

## v1.0.0 (2026-12-13)

First release.
