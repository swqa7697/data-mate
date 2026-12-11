#include "keychain.h"
#include <stdbool.h>

static int result(OSStatus status) {
    switch (status) {
    case errSecSuccess: return 0;
    case errSecItemNotFound: return 1;
    case errSecAuthFailed:
    case errSecUserCanceled: return 2;
    case errSecInteractionNotAllowed:
    case errSecInteractionRequired: return 3;
    case errSecDuplicateItem: return 4;
    default: return 5;
    }
}

// The caller serializes access to the process-wide Keychain interaction policy.
int dm_keychain_access(int op, const char *account, bool interactive,
                       const unsigned char *key, size_t length,
                       unsigned char *output, size_t capacity, size_t *written) {
    Boolean previous;
    OSStatus status = SecKeychainGetUserInteractionAllowed(&previous);
    if (status != errSecSuccess) return result(status);
    status = SecKeychainSetUserInteractionAllowed(interactive);
    if (status != errSecSuccess) return result(status);
    switch (op) {
    case 0: status = dm_load(NULL, account, interactive, output, capacity, written); break;
    case 1: status = dm_create(NULL, account, interactive, key, length); break;
    case 2: status = dm_delete(NULL, account, interactive); break;
    default: status = errSecParam; break;
    }
    OSStatus restored = SecKeychainSetUserInteractionAllowed(previous);
    return result(restored == errSecSuccess ? status : restored);
}
