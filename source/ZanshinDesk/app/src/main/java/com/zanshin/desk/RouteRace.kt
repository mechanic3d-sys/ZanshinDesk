package com.zanshin.desk

import okhttp3.Dns
import okhttp3.OkHttpClient
import java.io.IOException
import java.net.*
import java.security.KeyStore
import java.util.concurrent.*
import javax.net.SocketFactory
import javax.net.ssl.*

/** DNS is refreshed for each connection. A hint can only reorder this answer. */
internal class RouteOrder {
    @Volatile private var last: Pair<InetAddress, Long>? = null
    fun remember(ip: InetAddress?, now: Long) { last = ip?.let { it to now } }
    fun order(ips: List<InetAddress>, now: Long): List<InetAddress> {
        val hint = last ?: return ips
        return if (now - hint.second in 0L..45_000_000_000L)
            ips.sortedBy { it != hint.first } else ips
    }
}

private class Candidates(val ips: List<InetAddress>, val host: String) {
    val first = InetAddress.getByAddress(host, ips.first().address)
}

private class RaceFactory(
    val host: String, val port: Int, val ssl: SSLSocketFactory
) : SocketFactory(), Dns {
    private val order = RouteOrder()
    private companion object {
        val workers = Executors.newFixedThreadPool(6) { r ->
            Thread(r, "Zanshin-TLS").apply { isDaemon = true }
        }
    }
    // OkHttp passes the result of DNS lookup to Socket.connect on the same thread.
    private val pending = ThreadLocal<Candidates>()

    override fun lookup(hostname: String): List<InetAddress> {
        pending.remove()
        val ips = Dns.SYSTEM.lookup(hostname).distinct()
        if (hostname != host || ips.isEmpty()) return ips
        val batch = Candidates(order.order(ips, System.nanoTime()), host)
        pending.set(batch)
        return listOf(batch.first)
    }

    inner class Routed : Socket() {
        private val sockets = mutableSetOf<Socket>()
        @Volatile var verified: SSLSocket? = null
        override fun connect(endpoint: SocketAddress, timeout: Int) {
            val batch = pending.get()
            pending.remove()
            if (endpoint !is InetSocketAddress || endpoint.port != this@RaceFactory.port ||
                batch == null || endpoint.address != batch.first) {
                super.connect(endpoint, timeout)
                return
            }
            val results = ExecutorCompletionService<SSLSocket>(workers)
            val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(
                if (timeout > 0) timeout.toLong() else 10000L
            )
            val jobs = batch.ips.mapIndexed { i, ip ->
                results.submit(Callable {
                    Thread.sleep(i * 300L)
                    val raw = Socket()
                    synchronized(sockets) {
                        if (isClosed || Thread.currentThread().isInterrupted) {
                            raw.close()
                            throw SocketException("Cancelled")
                        }
                        sockets.add(raw)
                    }
                    try {
                        raw.tcpNoDelay = true
                        raw.connect(InetSocketAddress(ip, this@RaceFactory.port), 4500)
                        val secure = ssl.createSocket(raw, host, this@RaceFactory.port, true) as SSLSocket
                        secure.soTimeout = 5000
                        secure.sslParameters = secure.sslParameters.apply {
                            endpointIdentificationAlgorithm = "HTTPS"
                        }
                        secure.startHandshake()
                        if (!HttpsURLConnection.getDefaultHostnameVerifier().verify(host, secure.session)) {
                            throw SSLPeerUnverifiedException("Invalid backend certificate")
                        }
                        synchronized(sockets) {
                            sockets.remove(raw)
                            if (isClosed || Thread.currentThread().isInterrupted) {
                                secure.close()
                                throw SocketException("Cancelled")
                            }
                            sockets.add(secure)
                        }
                        secure
                    } catch (e: Exception) {
                        raw.close()
                        throw e
                    }
                })
            }
            var failure: IOException = SocketTimeoutException("TLS timeout")
            try {
                repeat(jobs.size) {
                    if (isClosed) throw SocketException("Cancelled")
                    val finished = results.poll(deadline - System.nanoTime(), TimeUnit.NANOSECONDS)
                        ?: throw SocketTimeoutException("TLS timeout")
                    try {
                        val winner = finished.get()
                        synchronized(sockets) {
                            if (isClosed) throw SocketException("Cancelled")
                            verified = winner
                        }
                        order.remember(winner.inetAddress, System.nanoTime())
                        return
                    } catch (e: ExecutionException) {
                        failure = e.cause as? IOException ?: IOException(e.cause)
                    }
                }
                order.remember(null, 0)
                throw failure
            } catch (e: InterruptedException) {
                Thread.currentThread().interrupt()
                throw java.io.InterruptedIOException()
            } finally {
                jobs.forEach { it.cancel(true) }
                synchronized(sockets) {
                    sockets.filter { it !== verified }.forEach { runCatching { it.close() } }
                    sockets.retainAll(listOfNotNull(verified))
                }
            }
        }
        override fun getInputStream() = verified?.inputStream ?: super.getInputStream()
        override fun getOutputStream() = verified?.outputStream ?: super.getOutputStream()
        override fun isConnected() = verified?.isConnected ?: super.isConnected()
        override fun close() {
            super.close()
            synchronized(sockets) { sockets.forEach { runCatching { it.close() } } }
        }
    }

    override fun createSocket(): Socket = Routed()
    override fun createSocket(h: String, p: Int) = Socket(h,p)
    override fun createSocket(h: InetAddress, p: Int) = Socket(h,p)
    override fun createSocket(h: String, p: Int, l: InetAddress, lp: Int) = Socket(h,p,l,lp)
    override fun createSocket(h: InetAddress, p: Int, l: InetAddress, lp: Int) = Socket(h,p,l,lp)
}

// The handshake has already completed, so restrict these connections to HTTP/1.1.
// OkHttp still verifies the hostname and applies its certificate pinner.
private class VerifiedFactory(private val delegate: SSLSocketFactory) : SSLSocketFactory() {
    override fun createSocket(s: Socket, h: String, p: Int, close: Boolean): Socket {
        val ready = (s as? RaceFactory.Routed)?.verified
        if (ready != null) {
            ready.soTimeout = s.soTimeout
            return ready
        }
        return delegate.createSocket(s,h,p,close)
    }
    override fun getDefaultCipherSuites() = delegate.defaultCipherSuites
    override fun getSupportedCipherSuites() = delegate.supportedCipherSuites
    override fun createSocket(h: String,p: Int) = delegate.createSocket(h,p)
    override fun createSocket(h: InetAddress,p: Int) = delegate.createSocket(h,p)
    override fun createSocket(h: String,p: Int,l: InetAddress,lp: Int) = delegate.createSocket(h,p,l,lp)
    override fun createSocket(h: InetAddress,p: Int,l: InetAddress,lp: Int) = delegate.createSocket(h,p,l,lp)
}

internal fun OkHttpClient.Builder.backendRoutes(url: okhttp3.HttpUrl): OkHttpClient.Builder {
    if (!url.isHttps) return this
    val managers = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm())
    managers.init(null as KeyStore?)
    val trust = managers.trustManagers.filterIsInstance<X509TrustManager>().single()
    val tls = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }.socketFactory
    val factory = RaceFactory(url.host, url.port, tls)
    return connectionSpecs(listOf(okhttp3.ConnectionSpec.Builder(okhttp3.ConnectionSpec.MODERN_TLS).supportsTlsExtensions(false).build()))
        .dns(factory).socketFactory(factory).sslSocketFactory(VerifiedFactory(tls), trust)
        .protocols(listOf(okhttp3.Protocol.HTTP_1_1))
        .retryOnConnectionFailure(false).followRedirects(false)
}
