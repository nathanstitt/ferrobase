import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Int32 } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
export type SelectEvent = Readonly<{
  index: Int32;
  revision: Int32;
  eventCount: Int32;
}>;
interface NativeProps extends ViewProps {
  mode: string;
  pageKeys: ReadonlyArray<string>;
  pageTitles: ReadonlyArray<string>;
  title: string;
  selectedIndex: Int32;
  headerShown: boolean;
  canGoBack: boolean;
  revision: Int32;
  acknowledgedEvent: Int32;
  onSelect?: DirectEventHandler<SelectEvent>;
  onBack?: DirectEventHandler<Readonly<{}>>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneLinuxNavigation';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneLinuxNavigation",
  directEventTypes: {
    topSelect: {
      registrationName: "onSelect"
    },
    topBack: {
      registrationName: "onBack"
    }
  },
  validAttributes: {
    mode: true,
    pageKeys: true,
    pageTitles: true,
    title: true,
    selectedIndex: true,
    headerShown: true,
    canGoBack: true,
    revision: true,
    acknowledgedEvent: true,
    ...ConditionallyIgnoredEventHandlers({
      onSelect: true,
      onBack: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
