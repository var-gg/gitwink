#import <AppKit/AppKit.h>
#import <CoreServices/CoreServices.h>
#include <stdatomic.h>

// Register before the Tauri run loop. By the time the webview is ready,
// the launch notification and its current Apple event have both gone away.
static atomic_bool foregroundLaunch;

void gitwink_observe_launch(void) {
    @autoreleasepool {
        // Sample before the runtime's did-finish delegate can activate the
        // app itself. An open-in-background request or a raw executable can
        // also deliver an ordinary 'oapp' event with the default-launch key.
        __block BOOL activeAtLaunch = NO;
        [[NSNotificationCenter defaultCenter]
            addObserverForName:NSApplicationWillFinishLaunchingNotification
                        object:nil
                         queue:nil
                    usingBlock:^(NSNotification *note) {
            activeAtLaunch = NSApp.active && !NSApp.hidden;
        }];
        [[NSNotificationCenter defaultCenter]
            addObserverForName:NSApplicationDidFinishLaunchingNotification
                        object:nil
                         queue:nil
                    usingBlock:^(NSNotification *note) {
            NSAppleEventDescriptor *event = NSAppleEventManager.sharedAppleEventManager.currentAppleEvent;
            NSAppleEventDescriptor *reason = [event paramDescriptorForKeyword:keyAEPropData];
            BOOL normal = [note.userInfo[NSApplicationLaunchIsDefaultLaunchKey] boolValue];
            BOOL background = [event paramDescriptorForKeyword:keyAELaunchedAsLogInItem] ||
                              [event paramDescriptorForKeyword:keyAELaunchedAsServiceItem] ||
                              reason.enumCodeValue == keyAELaunchedAsLogInItem ||
                              reason.enumCodeValue == keyAELaunchedAsServiceItem;
            atomic_store(&foregroundLaunch, activeAtLaunch && normal && !background && !NSApp.hidden &&
                event.eventClass == kCoreEventClass && event.eventID == kAEOpenApplication);
        }];
    }
}

bool gitwink_foreground_launch(void) {
    return atomic_load(&foregroundLaunch);
}
