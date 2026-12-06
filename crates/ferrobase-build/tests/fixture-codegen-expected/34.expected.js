// the device host for a composable imported from a react native `.kt` file:
// the app's generated view dispatch renders it with the element's props as
// json text, and reports each callback call back as an event.
import type { ViewProps } from 'react-native';
import type { DirectEventHandler, Double } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
type KotlinHostEvent = Readonly<{
  name: string;
  args: string;
}>;
type KotlinHostSizeEvent = Readonly<{
  width: Double;
  height: Double;
}>;
interface NativeProps extends ViewProps {
  // the kotlin source id the bundler derived from the imported file's path
  source: string;
  view: string;
  contractHash: string;
  props: string;
  onHostEvent?: DirectEventHandler<KotlinHostEvent>;
  onHostSizeChange?: DirectEventHandler<KotlinHostSizeEvent>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneKotlinHost';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneKotlinHost",
  directEventTypes: {
    topHostEvent: {
      registrationName: "onHostEvent"
    },
    topHostSizeChange: {
      registrationName: "onHostSizeChange"
    }
  },
  validAttributes: {
    source: true,
    view: true,
    contractHash: true,
    props: true,
    ...ConditionallyIgnoredEventHandlers({
      onHostEvent: true,
      onHostSizeChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
