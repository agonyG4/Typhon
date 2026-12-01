/* Separate, optional native PipeWire sink-monitor capture worker.
 * The compositor never links libpipewire. No microphone source is selected.
 * SPDX-License-Identifier: MIT */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>
#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>

struct monitor {
    struct pw_main_loop *loop;
    struct pw_stream *stream;
    struct spa_source *silence_timer;
    bool ever_streamed;
    bool paused;
    int failed;
};
static void stop(void *data, int signal_number) {
    (void)signal_number;
    pw_main_loop_quit(((struct monitor *)data)->loop);
}
static void emit_pcm(struct monitor *m, const uint8_t *p, size_t n) {
    n-=n%8;
    while(n) {
        size_t count=n>4096?4096:n;
        ssize_t wrote=write(STDOUT_FILENO,p,count);
        if(wrote==(ssize_t)count){p+=count;n-=count;continue;}
        if(wrote<0 && errno==EINTR)continue;
        if(wrote<0 && (errno==EAGAIN || errno==EWOULDBLOCK))break;
        m->failed=1;pw_main_loop_quit(m->loop);break;
    }
}
static void paused_silence(void *data, uint64_t expirations) {
    struct monitor *m=data;
    (void)expirations;
    // Only a stream that has successfully streamed may publish silence
    // during an ordinary PipeWire pause. Never hide failed startup.
    if(!m->paused || !m->ever_streamed)return;
    static const uint8_t silence[19200]={0};
    emit_pcm(m,silence,sizeof(silence));
}
static void state_changed(void *data, enum pw_stream_state old,
                          enum pw_stream_state state, const char *error) {
    (void)old;
    struct monitor *m=data;
    if(state==PW_STREAM_STATE_STREAMING)m->ever_streamed=true;
    m->paused=state==PW_STREAM_STATE_PAUSED && m->ever_streamed;
    struct timespec interval={.tv_sec=0,.tv_nsec=50000000};
    struct timespec disabled={0};
    if(m->silence_timer){
        pw_loop_update_timer(pw_main_loop_get_loop(m->loop),m->silence_timer,
            m->paused?&interval:&disabled,m->paused?&interval:&disabled,false);
    }
    if(state==PW_STREAM_STATE_ERROR || state==PW_STREAM_STATE_UNCONNECTED) {
        if(error) fprintf(stderr,"PipeWire monitor: %s\n",error);
        m->failed=1;
        pw_main_loop_quit(m->loop);
    }
}
static void process(void *data) {
    struct monitor *m=data;
    struct pw_buffer *b;
    while((b=pw_stream_dequeue_buffer(m->stream))) {
        struct spa_buffer *buf=b->buffer;
        if(buf->n_datas==1 && buf->datas[0].data && buf->datas[0].chunk) {
            struct spa_data *d=&buf->datas[0];
            uint32_t off=d->chunk->offset, n=d->chunk->size;
            if(off<=d->maxsize && n<=d->maxsize-off) {
                const uint8_t *p=(const uint8_t*)d->data+off;
                /* Nonblocking writes preserve stereo-frame alignment. */
                emit_pcm(m,p,n);
            }
        }
        pw_stream_queue_buffer(m->stream,b);
    }
}
static const struct pw_stream_events events={
    PW_VERSION_STREAM_EVENTS,
    .state_changed=state_changed,
    .process=process,
};
int main(int argc,char **argv) {
    (void)argc;(void)argv;
    signal(SIGPIPE,SIG_IGN);
    int flags=fcntl(STDOUT_FILENO,F_GETFL);
    if(flags<0 || fcntl(STDOUT_FILENO,F_SETFL,flags|O_NONBLOCK)<0)return 1;
    pw_init(NULL,NULL);
    struct monitor m={0};
    m.loop=pw_main_loop_new(NULL);
    if(!m.loop)return 1;
    struct pw_loop *loop=pw_main_loop_get_loop(m.loop);
    m.silence_timer=pw_loop_add_timer(loop,paused_silence,&m);
    if(!m.silence_timer){pw_main_loop_destroy(m.loop);return 1;}
    pw_loop_add_signal(loop,SIGTERM,stop,&m);
    pw_loop_add_signal(loop,SIGINT,stop,&m);
    m.stream=pw_stream_new_simple(loop,"Typhon wallpaper spectrum",
        pw_properties_new(PW_KEY_MEDIA_TYPE,"Audio",PW_KEY_MEDIA_CATEGORY,"Capture",
            PW_KEY_MEDIA_ROLE,"Music",PW_KEY_NODE_NAME,"typhon-wallpaper-monitor",
            PW_KEY_STREAM_CAPTURE_SINK,"true",NULL),&events,&m);
    if(!m.stream){pw_main_loop_destroy(m.loop);return 1;}
    uint8_t storage[1024];
    struct spa_pod_builder builder=SPA_POD_BUILDER_INIT(storage,sizeof(storage));
    const struct spa_pod *params[]={spa_format_audio_raw_build(&builder,SPA_PARAM_EnumFormat,
        &SPA_AUDIO_INFO_RAW_INIT(.format=SPA_AUDIO_FORMAT_F32_LE,.rate=48000,.channels=2,
            .position={SPA_AUDIO_CHANNEL_FL,SPA_AUDIO_CHANNEL_FR}))};
    int rc=pw_stream_connect(m.stream,PW_DIRECTION_INPUT,PW_ID_ANY,
        PW_STREAM_FLAG_AUTOCONNECT|PW_STREAM_FLAG_MAP_BUFFERS,params,1);
    if(rc>=0)pw_main_loop_run(m.loop);else m.failed=1;
    pw_stream_destroy(m.stream);
    pw_main_loop_destroy(m.loop);
    pw_deinit();
    return m.failed?1:0;
}
