// React Native and react-native-screens components whose JS is a `codegenNativeComponent`
// spec. Ferrobase's view-config codegen gives each one its static view config in the bundle.
// Each component is in its own error boundary: the screen shows `ok:<name>` or `err:<name>`.
// The two list probes are not specs. React Native's `VirtualizedList` has a typed class field with no value
// (`state: State;`). The Flow strip must remove it (G41): defined as `undefined`, it throws "property is not
// configurable".
import { Component, type ReactNode, useEffect, useState } from 'react'
import {
    ActivityIndicator,
    FlatList,
    Modal,
    RefreshControl,
    SafeAreaView,
    ScrollView,
    SectionList,
    Switch,
    Text,
    View,
} from 'react-native'
import { Screen, ScreenContainer } from 'react-native-screens'

class Probe extends Component<{ name: string; children: ReactNode }, { error?: string }> {
    state: { error?: string } = {}
    static getDerivedStateFromError(error: Error) {
        return { error: String(error?.message ?? error) }
    }
    componentDidCatch(error: Error) {
        console.error(`[fixture-native-views] err:${this.props.name}: ${error?.message}`)
    }
    render() {
        if (this.state.error) return <Text testID={`nv-${this.props.name}`}>{`err:${this.props.name}`}</Text>
        return (
            <View>
                {this.props.children}
                <Text testID={`nv-${this.props.name}`}>{`ok:${this.props.name}`}</Text>
            </View>
        )
    }
}

const LIST_DATA = ['a']
const SECTIONS = [{ title: 's', data: ['b'] }]

function renderRow({ item }: { item: string }) {
    return <Text>{`row:${item}`}</Text>
}

function renderSectionHeader({ section }: { section: { title: string } }) {
    return <Text>{`section:${section.title}`}</Text>
}

export default function NativeViews() {
    const [on, setOn] = useState(false)
    // The open modal covers the screen (on Android it is its own window), so it closes after 3 s,
    // and its onShow callback leaves a mark on the screen.
    const [modalOpen, setModalOpen] = useState(true)
    const [shown, setShown] = useState(false)
    useEffect(() => {
        const timer = setTimeout(() => setModalOpen(false), 3000)
        return () => clearTimeout(timer)
    }, [])
    return (
        <View nativeID="MARKER_NATIVE_VIEWS" style={{ flex: 1, paddingTop: 60 }}>
            <Probe name="switch">
                <Switch value={on} onValueChange={setOn} />
            </Probe>
            <Probe name="spinner">
                <ActivityIndicator color="#ff0000" />
            </Probe>
            <Probe name="refresh">
                <ScrollView style={{ height: 40 }} refreshControl={<RefreshControl refreshing={false} tintColor="#00ff00" />}>
                    <Text>scroll</Text>
                </ScrollView>
            </Probe>
            <Probe name="safearea">
                <SafeAreaView style={{ height: 20 }} />
            </Probe>
            <Probe name="screens">
                <ScreenContainer style={{ height: 40 }}>
                    <Screen activityState={2} style={{ flex: 1 }}>
                        <Text>in screen</Text>
                    </Screen>
                </ScreenContainer>
            </Probe>
            <Probe name="flatlist">
                <FlatList style={{ height: 40 }} data={LIST_DATA} renderItem={renderRow} />
            </Probe>
            <Probe name="sectionlist">
                <SectionList style={{ height: 60 }} sections={SECTIONS} renderItem={renderRow} renderSectionHeader={renderSectionHeader} />
            </Probe>
            <Probe name="modal">
                <Modal visible={false} transparent animationType="none">
                    <Text>in modal</Text>
                </Modal>
            </Probe>
            <Probe name="modal-open">
                <Text>{shown ? 'modal:onShow' : 'modal:notShown'}</Text>
                {/* the open modal takes the touches; a flow waits for this text before it taps */}
                <Text>{modalOpen ? 'modal-state:open' : 'modal-state:closed'}</Text>
                <Modal visible={modalOpen} transparent animationType="none" onShow={() => setShown(true)}>
                    <View style={{ marginTop: 600, alignItems: 'center' }}>
                        <Text>modal:shown</Text>
                    </View>
                </Modal>
            </Probe>
        </View>
    )
}
