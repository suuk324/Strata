import Foundation

/// Bit-exact GF(2^8) Cauchy Reed-Solomon erasure decoder matching Rust `lumadesk-proto::fec`.
enum ReedSolomonFEC {
    private static let tables: (exp: [UInt8], log: [UInt8]) = {
        var exp = [UInt8](repeating: 0, count: 512)
        var log = [UInt8](repeating: 0, count: 256)
        var x: UInt16 = 1
        for i in 0..<255 {
            exp[i] = UInt8(x)
            exp[i + 255] = UInt8(x)
            log[Int(x)] = UInt8(i)
            x <<= 1
            if (x & 0x100) != 0 {
                x ^= 0x11D
            }
        }
        exp[510] = exp[0]
        exp[511] = exp[1]
        return (exp, log)
    }()

    @inline(__always)
    private static func gfMul(_ a: UInt8, _ b: UInt8) -> UInt8 {
        if a == 0 || b == 0 { return 0 }
        return tables.exp[Int(tables.log[Int(a)]) + Int(tables.log[Int(b)])]
    }

    @inline(__always)
    private static func gfInv(_ a: UInt8) -> UInt8 {
        if a == 0 { return 0 }
        return tables.exp[255 - Int(tables.log[Int(a)])]
    }

    @inline(__always)
    private static func cauchyCoeff(m: Int, p: Int, d: Int) -> UInt8 {
        let denom = UInt8(p) ^ UInt8(m + d)
        return gfInv(denom)
    }

    private static func xorMul(_ dst: inout [UInt8], _ src: [UInt8], coeff: UInt8) {
        if coeff == 0 { return }
        let count = min(dst.count, src.count)
        if coeff == 1 {
            for i in 0..<count {
                dst[i] ^= src[i]
            }
            return
        }
        let logC = Int(tables.log[Int(coeff)])
        let exp = tables.exp
        let log = tables.log
        for i in 0..<count {
            let s = src[i]
            if s != 0 {
                dst[i] ^= exp[Int(log[Int(s)]) + logC]
            }
        }
    }

    static func decodeMissingData(shards: inout [[UInt8]?], k: Int, m: Int) -> Bool {
        guard k > 0, m > 0, k + m <= 255, shards.count == k + m else { return false }
        var missingData: [Int] = []
        var presentData: [Int] = []
        var shardLen = 0

        for d in 0..<k {
            if let buf = shards[d] {
                shardLen = buf.count
                presentData.append(d)
            } else {
                missingData.append(d)
            }
        }
        if missingData.isEmpty { return true }

        var presentParity: [Int] = []
        for p in 0..<m {
            if let buf = shards[k + p] {
                shardLen = buf.count
                presentParity.append(p)
            }
        }
        let r = missingData.count
        guard presentParity.count >= r, shardLen > 0 else { return false }
        let usedParity = Array(presentParity.prefix(r))

        var rhs = Array(repeating: [UInt8](repeating: 0, count: shardLen), count: r)
        for row in 0..<r {
            let p = usedParity[row]
            guard let pBuf = shards[k + p] else { return false }
            rhs[row] = pBuf
            for d in presentData {
                if let dBuf = shards[d] {
                    xorMul(&rhs[row], dBuf, coeff: cauchyCoeff(m: m, p: p, d: d))
                }
            }
        }

        var mat = Array(repeating: [UInt8](repeating: 0, count: r), count: r)
        var inv = Array(repeating: [UInt8](repeating: 0, count: r), count: r)
        for row in 0..<r {
            inv[row][row] = 1
            for col in 0..<r {
                mat[row][col] = cauchyCoeff(m: m, p: usedParity[row], d: missingData[col])
            }
        }

        for col in 0..<r {
            guard let pivotRow = (col..<r).first(where: { mat[$0][col] != 0 }) else {
                return false
            }
            if pivotRow != col {
                mat.swapAt(col, pivotRow)
                inv.swapAt(col, pivotRow)
            }
            let invPivot = gfInv(mat[col][col])
            if invPivot != 1 {
                for j in 0..<r {
                    mat[col][j] = gfMul(mat[col][j], invPivot)
                    inv[col][j] = gfMul(inv[col][j], invPivot)
                }
            }
            for row in 0..<r where row != col && mat[row][col] != 0 {
                let factor = mat[row][col]
                for j in 0..<r {
                    mat[row][j] ^= gfMul(factor, mat[col][j])
                    inv[row][j] ^= gfMul(factor, inv[col][j])
                }
            }
        }

        for idx in 0..<r {
            let d = missingData[idx]
            var recovered = [UInt8](repeating: 0, count: shardLen)
            for row in 0..<r {
                xorMul(&recovered, rhs[row], coeff: inv[idx][row])
            }
            shards[d] = recovered
        }
        return true
    }
}
