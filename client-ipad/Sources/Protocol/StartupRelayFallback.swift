/// Allows one relay retry after an authorized direct connection stalls before its first frame.
struct StartupRelayFallback {
    private var attempted = false

    mutating func takeRetry(stalledOnAuthorizedDirect: Bool, canReadHostBeacon: Bool) -> Bool {
        guard stalledOnAuthorizedDirect, canReadHostBeacon, !attempted else { return false }
        attempted = true
        return true
    }
}
